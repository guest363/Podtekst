use std::collections::HashSet;
use std::path::Path;

use serde::Deserialize;
use tokenizers::pipeline::Model;
use tokenizers::Tokenizer;

use super::unigram::{encode_text_ids, model_kind, UnigramTokenizer};

#[derive(Deserialize)]
struct TokenizerHeader {
    model: ModelHeader,
}

#[derive(Deserialize)]
struct ModelHeader {
    #[serde(default)]
    unk_token: Option<String>,
}

fn model_unk_token(raw: &str) -> Option<String> {
    serde_json::from_str::<TokenizerHeader>(raw)
        .ok()
        .and_then(|header| header.model.unk_token)
}

/// Единый токенизатор по HuggingFace `tokenizer.json` с автодетектом `Unigram` / `BPE`.
pub enum TextTokenizer {
    Unigram(UnigramTokenizer),
    Bpe(Box<BpeTokenizer>),
}

impl TextTokenizer {
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|err| format!("Ошибка чтения tokenizer.json {}: {err}", path.display()))?;
        Self::from_json_str(&raw)
    }

    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let model_unk = model_unk_token(raw);
        let tokenizer = tokenizers::from_str(raw)
            .map_err(|err| format!("Ошибка загрузки tokenizer.json: {err}"))?;
        match model_kind(tokenizer.get_model()) {
            "Unigram" => UnigramTokenizer::from_tokenizer(tokenizer).map(Self::Unigram),
            "BPE" => BpeTokenizer::from_tokenizer(tokenizer, model_unk.as_deref())
                .map(Box::new)
                .map(Self::Bpe),
            other => Err(format!("Неподдерживаемый тип токенизатора: {other}")),
        }
    }

    pub fn pad_id(&self) -> i64 {
        match self {
            Self::Unigram(u) => u.pad_id(),
            Self::Bpe(b) => b.pad_id(),
        }
    }

    pub fn vocab_size(&self) -> usize {
        match self {
            Self::Unigram(u) => u.vocab_size(),
            Self::Bpe(b) => b.vocab_size(),
        }
    }

    pub fn is_bpe(&self) -> bool {
        matches!(self, Self::Bpe(_))
    }

    pub fn encode_single(&self, text: &str, max_len: usize) -> Vec<i64> {
        match self {
            Self::Unigram(u) => u.encode_single(text, max_len),
            Self::Bpe(b) => b.encode_single(text, max_len),
        }
    }

    pub fn encode_text(&self, text: &str) -> Vec<i64> {
        match self {
            Self::Unigram(u) => u.encode_text(text),
            Self::Bpe(b) => b.encode_text(text),
        }
    }
}

/// Токенизатор BPE из HuggingFace `tokenizer.json` (ByteLevel / Metaspace).
pub struct BpeTokenizer {
    tokenizer: Tokenizer,
    bos_id: Option<i64>,
    eos_id: Option<i64>,
    pad_id: i64,
    unk_id: i64,
    vocab_size: usize,
    special_ids: HashSet<i64>,
}

impl BpeTokenizer {
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let model_unk = model_unk_token(raw);
        let tokenizer = tokenizers::from_str(raw)
            .map_err(|err| format!("Ошибка загрузки tokenizer.json: {err}"))?;
        Self::from_tokenizer(tokenizer, model_unk.as_deref())
    }

    pub(crate) fn from_tokenizer(
        tokenizer: Tokenizer,
        model_unk_token: Option<&str>,
    ) -> Result<Self, String> {
        if !matches!(tokenizer.get_model(), Model::BPE(_)) {
            return Err(format!(
                "Неподдерживаемый тип токенизатора: {}",
                model_kind(tokenizer.get_model())
            ));
        }
        if tokenizer.get_vocab_size(false) == 0 {
            return Err("Пустой словарь BPE".to_string());
        }

        let template = tokenizer.get_post_processor().single();
        let mut bos_id = template
            .prefix
            .first()
            .map(|(token, _)| i64::from(token.id()));
        let mut eos_id = template
            .suffix
            .last()
            .map(|(token, _)| i64::from(token.id()));
        if bos_id.is_none() && eos_id.is_none() {
            bos_id = token_id(&tokenizer, "<s>")
                .or_else(|| token_id(&tokenizer, "[CLS]"))
                .or_else(|| token_id(&tokenizer, "<bos>"));
            eos_id = token_id(&tokenizer, "</s>")
                .or_else(|| token_id(&tokenizer, "[SEP]"))
                .or_else(|| token_id(&tokenizer, "<eos>"));
        }

        let pad_id = token_id(&tokenizer, "<pad>")
            .or_else(|| token_id(&tokenizer, "[PAD]"))
            .unwrap_or(0);
        let unk_id = model_unk_token
            .and_then(|token| token_id(&tokenizer, token))
            .or_else(|| token_id(&tokenizer, "<unk>"))
            .or_else(|| token_id(&tokenizer, "[UNK]"))
            .unwrap_or(3);
        let vocab_size = tokenizer
            .get_vocab(true)
            .map(|(_, id)| id as usize + 1)
            .max()
            .unwrap_or(0)
            .max(tokenizer.get_vocab_size(false));
        let special_ids: HashSet<i64> = tokenizer
            .get_added_vocabulary()
            .get_added_tokens_decoder()
            .filter(|(_, token)| token.special)
            .map(|(id, _)| i64::from(id))
            .collect();

        Ok(Self {
            tokenizer,
            bos_id,
            eos_id,
            pad_id,
            unk_id,
            vocab_size,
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
        let extra = usize::from(self.bos_id.is_some()) + usize::from(self.eos_id.is_some());
        let take = ids.len().min(max_len.saturating_sub(extra));
        let mut out = Vec::with_capacity(take + extra);
        if let Some(bos) = self.bos_id {
            if out.len() < max_len {
                out.push(bos);
            }
        }
        let room = max_len.saturating_sub(out.len() + usize::from(self.eos_id.is_some()));
        out.extend_from_slice(&ids[..take.min(room)]);
        if let Some(eos) = self.eos_id {
            if out.len() < max_len {
                out.push(eos);
            }
        }
        out
    }

    pub fn encode_text(&self, text: &str) -> Vec<i64> {
        if text.is_empty() {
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

fn token_id(tokenizer: &Tokenizer, token: &str) -> Option<i64> {
    tokenizer.token_to_id(token).map(i64::from)
}

#[cfg(test)]
mod tests {
    use super::TextTokenizer;

    fn sample_bpe_byte_level_json() -> &'static str {
        r#"{
            "version": "1.0",
            "truncation": null,
            "padding": null,
            "added_tokens": [
                {"id": 0, "content": "<pad>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true, "control": false},
                {"id": 1, "content": "<s>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true, "control": false},
                {"id": 2, "content": "</s>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true, "control": false},
                {"id": 3, "content": "<unk>", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true, "control": false}
            ],
            "normalizer": null,
            "pre_tokenizer": {
                "type": "ByteLevel",
                "add_prefix_space": false,
                "use_regex": true
            },
            "post_processor": {
                "type": "RobertaProcessing",
                "sep": ["</s>", 2],
                "cls": ["<s>", 1],
                "trim_offsets": true,
                "add_prefix_space": false
            },
            "decoder": {
                "type": "ByteLevel",
                "add_prefix_space": true,
                "trim_offsets": true,
                "use_regex": true
            },
            "model": {
                "type": "BPE",
                "vocab": {
                    "<pad>": 0,
                    "<s>": 1,
                    "</s>": 2,
                    "<unk>": 3,
                    "s": 4,
                    "e": 5,
                    "a": 6,
                    "r": 7,
                    "c": 8,
                    "h": 9,
                    "_": 10,
                    ":": 11,
                    "Ġ": 12,
                    "Ð": 13,
                    "¿": 14,
                    "Ģ": 15,
                    "¸": 16,
                    "²": 17,
                    "µ": 18,
                    "Ñ": 19,
                    "Ĥ": 20,
                    "se": 21,
                    "ar": 22,
                    "ch": 23,
                    "search": 24,
                    "Ð¿": 25,
                    "ÑĢ": 26,
                    "Ð¸": 27,
                    "Ð²": 28,
                    "Ðµ": 29,
                    "ÑĤ": 30,
                    "ĠÐ¿": 31,
                    "ĠÐ¿ÑĢ": 32,
                    "Ð¸Ð²": 33,
                    "ÐµÑĤ": 34,
                    "ĠÐ¿ÑĢÐ¸Ð²": 35,
                    "ĠÐ¿ÑĢÐ¸Ð²ÐµÑĤ": 36,
                    "sear": 37
                },
                "merges": [
                    "s e",
                    "a r",
                    "c h",
                    "se ar",
                    "sear ch",
                    "Ð ¿",
                    "Ñ Ģ",
                    "Ð ¸",
                    "Ð ²",
                    "Ð µ",
                    "Ñ Ĥ",
                    "Ġ Ð¿",
                    "ĠÐ¿ ÑĢ",
                    "Ð¸ Ð²",
                    "Ðµ ÑĤ",
                    ["ĠÐ¿ÑĢ", "Ð¸Ð²"],
                    ["ĠÐ¿ÑĢÐ¸Ð²", "ÐµÑĤ"]
                ]
            }
        }"#
    }

    #[test]
    fn autodetects_bpe_byte_level_and_applies_roberta_specials() {
        let tok = TextTokenizer::from_json_str(sample_bpe_byte_level_json()).unwrap();
        assert!(tok.is_bpe());
        assert_eq!(tok.pad_id(), 0);
        assert_eq!(tok.vocab_size(), 38);

        let ids = tok.encode_single("search_ привет", 512);
        assert_eq!(ids, vec![1, 24, 10, 36, 2]);
        assert_eq!(tok.encode_text("search_ привет"), vec![24, 10, 36]);
    }

    #[test]
    fn bpe_truncates_and_blocks_special_literal_in_text() {
        let tok = TextTokenizer::from_json_str(sample_bpe_byte_level_json()).unwrap();
        let long = "search ".repeat(10);
        let ids = tok.encode_single(&long, 5);
        assert_eq!(ids.len(), 5);
        assert_eq!(ids[0], 1);
        assert_eq!(ids[4], 2);

        let lit = tok.encode_text("</s>");
        assert!(!lit.contains(&2));
    }

    #[test]
    fn bpe_empty_and_short_limits_keep_contract() {
        let tok = TextTokenizer::from_json_str(sample_bpe_byte_level_json()).unwrap();
        assert!(tok.encode_text("").is_empty());
        assert_eq!(tok.encode_single("", 8), vec![1, 2]);
        assert_eq!(tok.encode_single("search", 1), vec![1]);
        assert!(tok.encode_single("search", 0).is_empty());
    }

    #[test]
    fn bpe_supports_metaspace_and_byte_fallback() {
        let mut vocab = serde_json::Map::new();
        for (tok, id) in [
            ("<pad>", 0),
            ("<s>", 1),
            ("</s>", 2),
            ("<unk>", 3),
            ("▁", 4),
            ("т", 5),
            ("е", 6),
            ("с", 7),
            ("▁т", 8),
            ("ес", 9),
            ("▁тес", 10),
            ("<0x7A>", 11),
        ] {
            vocab.insert(tok.to_string(), serde_json::Value::from(id));
        }
        let mut next_id = 12;
        for byte in 0..=255u16 {
            let tok = format!("<0x{byte:02X}>");
            if tok != "<0x7A>" {
                vocab.insert(tok, serde_json::Value::from(next_id));
                next_id += 1;
            }
        }
        let added = |content: &str, id: i64| {
            serde_json::json!({
                "id": id,
                "content": content,
                "single_word": false,
                "lstrip": false,
                "rstrip": false,
                "normalized": false,
                "special": true,
                "control": false
            })
        };
        let raw = serde_json::json!({
            "added_tokens": [
                added("<pad>", 0),
                added("<s>", 1),
                added("</s>", 2),
                added("<unk>", 3)
            ],
            "pre_tokenizer": {
                "type": "Metaspace",
                "replacement": "▁",
                "prepend_scheme": "always",
                "split": true
            },
            "model": {
                "type": "BPE",
                "byte_fallback": true,
                "vocab": vocab,
                "merges": [
                    "▁ т",
                    "е с",
                    "▁т ес"
                ]
            }
        })
        .to_string();
        let tok = TextTokenizer::from_json_str(&raw).unwrap();
        assert!(tok.is_bpe());
        assert_eq!(tok.encode_single("тес z", 32), vec![1, 10, 4, 11, 2]);
    }

    #[test]
    fn bpe_uses_model_unk_token_from_json() {
        let added = |content: &str, id: i64| {
            serde_json::json!({
                "id": id,
                "content": content,
                "single_word": false,
                "lstrip": false,
                "rstrip": false,
                "normalized": false,
                "special": true,
                "control": false
            })
        };
        let raw = serde_json::json!({
            "version": "1.0",
            "added_tokens": [
                added("<pad>", 0),
                added("<s>", 1),
                added("</s>", 2),
                added("<|unk|>", 11)
            ],
            "pre_tokenizer": {
                "type": "Metaspace",
                "replacement": "▁",
                "prepend_scheme": "always",
                "split": true
            },
            "model": {
                "type": "BPE",
                "unk_token": "<|unk|>",
                "fuse_unk": true,
                "vocab": {
                    "<pad>": 0,
                    "<s>": 1,
                    "</s>": 2,
                    "▁": 4,
                    "т": 5,
                    "е": 6,
                    "с": 7,
                    "▁т": 8,
                    "ес": 9,
                    "▁тес": 10,
                    "<|unk|>": 11
                },
                "merges": [
                    "▁ т",
                    "е с",
                    "▁т ес"
                ]
            }
        })
        .to_string();
        let tok = TextTokenizer::from_json_str(&raw).unwrap();
        assert_eq!(tok.encode_single("тес z", 32), vec![1, 10, 4, 11, 2]);
        assert_eq!(tok.encode_text("<|unk|>"), vec![4, 11]);
    }

    #[test]
    fn autodetects_unigram_model() {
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
                "vocab": [["<s>", 0.0], ["<pad>", 0.0], ["</s>", 0.0], ["<unk>", 0.0], ["▁тест", -1.0]]
            }
        }"#;
        let tok = TextTokenizer::from_json_str(raw).unwrap();
        assert!(!tok.is_bpe());
        assert_eq!(tok.pad_id(), 1);
        assert_eq!(tok.vocab_size(), 5);
        assert_eq!(tok.encode_single("тест", 16), vec![0, 4, 2]);
    }
}
