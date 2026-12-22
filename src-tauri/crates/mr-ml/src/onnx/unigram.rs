use std::collections::HashSet;
use std::path::Path;

use tokenizers::pipeline::Model;
use tokenizers::{EncodeOptions, Tokenizer};

/// Токенизатор SentencePiece Unigram из `tokenizer.json` для XLM-R / BGE-M3.
pub struct UnigramTokenizer {
    tokenizer: Tokenizer,
    bos_id: i64,
    pad_id: i64,
    eos_id: i64,
    unk_id: i64,
    special_ids: HashSet<i64>,
    vocab_size: usize,
}

impl UnigramTokenizer {
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|err| format!("Ошибка чтения tokenizer.json {}: {err}", path.display()))?;
        Self::from_json_str(&raw)
    }

    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let tokenizer = parse_tokenizer(raw)?;
        Self::from_tokenizer(tokenizer)
    }

    pub(crate) fn from_tokenizer(tokenizer: Tokenizer) -> Result<Self, String> {
        let unk_id = match tokenizer.get_model() {
            Model::Unigram(model) => model.unk_id().map(i64::from),
            other => {
                return Err(format!(
                    "Неподдерживаемый тип токенизатора: {}",
                    model_kind(other)
                ));
            }
        };
        if tokenizer.get_vocab_size(false) == 0 {
            return Err("Пустой словарь Unigram".to_string());
        }

        let bos_id = token_id(&tokenizer, "<s>").unwrap_or(0);
        let pad_id = token_id(&tokenizer, "<pad>").unwrap_or(1);
        let eos_id = token_id(&tokenizer, "</s>").unwrap_or(2);
        let unk_id = unk_id
            .or_else(|| token_id(&tokenizer, "<unk>"))
            .unwrap_or(3);

        let mut special_ids: HashSet<i64> = tokenizer
            .get_added_vocabulary()
            .get_added_tokens_decoder()
            .filter(|(_, token)| token.special)
            .map(|(id, _)| i64::from(id))
            .collect();
        special_ids.extend([bos_id, pad_id, eos_id, unk_id]);

        let vocab_size = tokenizer
            .get_vocab(true)
            .map(|(_, id)| id as usize + 1)
            .max()
            .unwrap_or(0)
            .max(tokenizer.get_vocab_size(false));
        Ok(Self {
            vocab_size,
            tokenizer,
            bos_id,
            pad_id,
            eos_id,
            unk_id,
            special_ids,
        })
    }

    pub fn pad_id(&self) -> i64 {
        self.pad_id
    }

    pub fn vocab_size(&self) -> usize {
        self.vocab_size
    }

    pub fn encode_single(&self, text: &str, max_len: usize) -> Vec<i64> {
        let ids = self.encode_text(text);
        let take = ids.len().min(max_len.saturating_sub(2));
        let mut out = Vec::with_capacity(take + 2);
        out.push(self.bos_id);
        out.extend_from_slice(&ids[..take]);
        out.push(self.eos_id);
        out
    }

    pub fn encode_pair(&self, query: &str, document: &str, max_len: usize) -> Vec<i64> {
        let q_ids = self.encode_text(query);
        let d_ids = self.encode_text(document);
        self.pack_pair(&q_ids, &d_ids, max_len)
    }

    pub fn pack_pair(&self, q_ids: &[i64], d_ids: &[i64], max_len: usize) -> Vec<i64> {
        let budget = max_len.saturating_sub(4);
        let (q_len, d_len) = if q_ids.len() + d_ids.len() > budget {
            let max_q = (budget / 2)
                .max(budget.saturating_sub(d_ids.len()))
                .min(q_ids.len());
            let max_d = budget.saturating_sub(max_q).min(d_ids.len());
            (max_q, max_d)
        } else {
            (q_ids.len(), d_ids.len())
        };

        let mut out = Vec::with_capacity(q_len + d_len + 4);
        out.push(self.bos_id);
        out.extend_from_slice(&q_ids[..q_len]);
        out.push(self.eos_id);
        out.push(self.eos_id);
        out.extend_from_slice(&d_ids[..d_len]);
        out.push(self.eos_id);
        out
    }

    pub fn encode_text(&self, text: &str) -> Vec<i64> {
        if text.trim().is_empty() {
            return Vec::new();
        }
        let mut ids = encode_text_ids(&self.tokenizer, text);
        for id in &mut ids {
            if self.special_ids.contains(id) {
                *id = self.unk_id;
            }
        }
        ids
    }
}

pub(crate) fn token_id(tokenizer: &Tokenizer, token: &str) -> Option<i64> {
    tokenizer.token_to_id(token).map(i64::from)
}

pub(crate) fn model_kind(model: &Model) -> &'static str {
    match model {
        Model::BPE(_) => "BPE",
        Model::Unigram(_) => "Unigram",
        _ => "неизвестный",
    }
}

pub(crate) fn parse_tokenizer(raw: &str) -> Result<Tokenizer, String> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|err| format!("tokenizer.json: {err}"))?;
    tokenizer_from_value(value)
}

pub(crate) fn tokenizer_from_value(mut value: serde_json::Value) -> Result<Tokenizer, String> {
    if let Some(added) = value
        .get_mut("added_tokens")
        .and_then(serde_json::Value::as_array_mut)
    {
        added.retain(|token| {
            token
                .get("special")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(true)
        });
    }
    let body = serde_json::to_string(&value).map_err(|err| format!("tokenizer.json: {err}"))?;
    tokenizers::from_str(&body).map_err(|err| format!("tokenizer.json: {err}"))
}

pub(crate) fn encode_text_ids(tokenizer: &Tokenizer, text: &str) -> Vec<i64> {
    let options = EncodeOptions::no_specials()
        .with_encode_special_tokens(true)
        .without_padding()
        .without_truncation();
    let mut encodings = match tokenizer.encode(text, &options).wait() {
        Ok(encodings) => encodings,
        Err(error) => {
            // Текст в лог не пишем [P12]: причины и длины достаточно.
            log::warn!("токенизатор не принял текст ({} байт): {error}", text.len());
            return Vec::new();
        }
    };
    encodings
        .pop()
        .map(|encoding| encoding.ids().iter().map(|&id| i64::from(id)).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::UnigramTokenizer;

    fn sample_tokenizer() -> UnigramTokenizer {
        let raw = r#"{
            "added_tokens": [
                {"id": 0, "content": "<s>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true, "control": false},
                {"id": 1, "content": "<pad>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true, "control": false},
                {"id": 2, "content": "</s>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true, "control": false},
                {"id": 3, "content": "<unk>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true, "control": false}
            ],
            "pre_tokenizer": {
                "type": "Metaspace",
                "replacement": "▁",
                "prepend_scheme": "always",
                "split": true
            },
            "model": {
                "type": "Unigram",
                "unk_id": 3,
                "vocab": [
                    ["<s>", 0.0],
                    ["<pad>", 0.0],
                    ["</s>", 0.0],
                    ["<unk>", 0.0],
                    ["▁привет", -1.2],
                    ["▁при", -2.5],
                    ["вет", -2.4],
                    ["▁мир", -1.1],
                    [",", -0.8],
                    ["!", -0.9],
                    ["?", -1.0]
                ]
            }
        }"#;
        UnigramTokenizer::from_json_str(raw).expect("валидный тестовый словарь")
    }

    #[test]
    fn encodes_xlmr_pair_with_double_eos_separator() {
        let tok = sample_tokenizer();
        let ids = tok.encode_pair("привет,", "мир!", 64);
        assert_eq!(ids, vec![0, 4, 8, 2, 2, 7, 9, 2]);
    }

    #[test]
    fn special_literal_in_text_is_not_matched_as_special_id() {
        let tok = sample_tokenizer();
        let ids = tok.encode_text("</s>");
        assert!(!ids.contains(&2));
    }

    #[test]
    fn truncates_long_document_preserving_pair_markers() {
        let tok = sample_tokenizer();
        let long_doc = vec!["мир!"; 20].join(" ");
        let ids = tok.encode_pair("привет", &long_doc, 10);
        assert_eq!(ids.len(), 10);
        assert_eq!(ids[0], 0);
        assert_eq!(ids[1], 4);
        assert_eq!(ids[2], 2);
        assert_eq!(ids[3], 2);
        assert_eq!(ids[9], 2);
    }

    #[test]
    fn empty_text_and_short_limits_keep_contract() {
        let tok = sample_tokenizer();
        assert!(tok.encode_text("").is_empty());
        assert!(tok.encode_text("   ").is_empty());
        assert_eq!(tok.encode_single("", 8), vec![0, 2]);
        assert_eq!(tok.encode_single("привет", 1), vec![0, 2]);
        assert_eq!(tok.pack_pair(&[], &[], 3), vec![0, 2, 2, 2]);
    }
}
