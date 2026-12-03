use std::collections::HashMap;
use std::path::Path;

use super::accel::SessionProfile;
use super::session::{OrtSession, ShapeDataI64};
use super::unigram::UnigramTokenizer;

// Потолок 512 токенов и батч 4 удерживают RSS реранкера в безопасных пределах:
// при 8192×16 матрица внимания BGE давала пики до ~28 GiB и OOM-kill.
pub const MAX_RERANK_TOKENS: usize = 512;
const RERANK_BATCH_SIZE: usize = 4;

/// Локальный кросс-энкодер `bge-reranker-v2-m3` INT8 поверх ONNX Runtime.
pub struct BgeReranker {
    session: OrtSession,
    tokenizer: UnigramTokenizer,
    input_ids_name: String,
    attention_mask_name: String,
    token_type_name: Option<String>,
    output_name: String,
}

impl BgeReranker {
    pub fn load(model_dir: &Path) -> Result<Self, String> {
        let model_path = model_dir.join("model_int8.onnx");
        if !model_path.exists() {
            return Err(format!("Не найден файл модели {}", model_path.display()));
        }
        let tok_path = model_dir.join("tokenizer.json");
        let tokenizer = UnigramTokenizer::from_file(&tok_path)?;
        let session = OrtSession::load_with_profile(&model_path, 0, SessionProfile::CpuOnly)?;

        let input_ids_name = resolve_name(&session.input_names, "input_ids")
            .ok_or_else(|| "Вход input_ids не найден в модели реранкера".to_string())?;
        let attention_mask_name = resolve_name(&session.input_names, "attention_mask")
            .ok_or_else(|| "Вход attention_mask не найден в модели реранкера".to_string())?;
        let token_type_name = resolve_name(&session.input_names, "token_type_ids");
        let output_name = resolve_name(&session.output_names, "logits")
            .or_else(|| session.output_names.first().cloned())
            .ok_or_else(|| "Выходной тензор не найден в модели реранкера".to_string())?;

        Ok(Self {
            session,
            tokenizer,
            input_ids_name,
            attention_mask_name,
            token_type_name,
            output_name,
        })
    }

    pub fn score_pairs(&mut self, pairs: &[(&str, &str)]) -> Result<Vec<f32>, String> {
        if pairs.is_empty() {
            return Ok(Vec::new());
        }

        let encoded: Vec<Vec<i64>> = pairs
            .iter()
            .map(|(q, d)| self.tokenizer.encode_pair(q, d, MAX_RERANK_TOKENS))
            .collect();
        // Сортировка по длине убирает лишний паддинг в CPU-батчах с разбросом длин реплик.
        let mut order: Vec<usize> = (0..encoded.len()).collect();
        order.sort_unstable_by_key(|&i| encoded[i].len());

        let mut scores = vec![0.0_f32; pairs.len()];
        let pad_id = self.tokenizer.pad_id();

        for batch in order.chunks(RERANK_BATCH_SIZE) {
            let max_seq = batch.last().map(|&i| encoded[i].len()).unwrap_or(1).max(1);
            let batch_size = batch.len();

            let mut input_ids = vec![pad_id; batch_size * max_seq];
            let mut attention_mask = vec![0_i64; batch_size * max_seq];
            for (row, &orig_idx) in batch.iter().enumerate() {
                let tokens = &encoded[orig_idx];
                let offset = row * max_seq;
                input_ids[offset..offset + tokens.len()].copy_from_slice(tokens);
                attention_mask[offset..offset + tokens.len()].fill(1);
            }

            let shape = vec![batch_size as i64, max_seq as i64];
            let mut i64_inputs: HashMap<String, ShapeDataI64> = HashMap::new();
            i64_inputs.insert(self.input_ids_name.clone(), (shape.clone(), input_ids));
            i64_inputs.insert(
                self.attention_mask_name.clone(),
                (shape.clone(), attention_mask),
            );
            if let Some(ref tt_name) = self.token_type_name {
                i64_inputs.insert(tt_name.clone(), (shape, vec![0_i64; batch_size * max_seq]));
            }

            let mut outputs = self.session.run_mixed(HashMap::new(), i64_inputs)?;
            let (_, values) = outputs
                .remove(&self.output_name)
                .ok_or_else(|| format!("Выход {} отсутствует в ответе ORT", self.output_name))?;
            if values.len() != batch_size {
                return Err(format!(
                    "Некорректная длина логитов реранкера: {} при батче {}",
                    values.len(),
                    batch_size
                ));
            }
            if let Some(bad) = values.iter().position(|v| !v.is_finite()) {
                return Err(format!("Некорректный нечисловой логит в позиции {bad}"));
            }
            for (&orig_idx, val) in batch.iter().zip(values) {
                scores[orig_idx] = val;
            }
        }

        Ok(scores)
    }
}

fn resolve_name(names: &[String], expected: &str) -> Option<String> {
    names.iter().find(|name| name.as_str() == expected).cloned()
}

#[cfg(test)]
mod tests {
    use super::super::unigram::UnigramTokenizer;
    use super::{BgeReranker, MAX_RERANK_TOKENS, RERANK_BATCH_SIZE};
    use std::path::Path;

    #[test]
    fn missing_dir_fails_with_clear_message() {
        let missing = Path::new("/tmp/nonexistent-podtekst-reranker-dir");
        let err = BgeReranker::load(missing)
            .err()
            .expect("ошибка отсутствующей модели");
        assert!(err.contains("model_int8.onnx"));
    }

    #[test]
    fn reranker_memory_caps_are_bounded() {
        assert_eq!(MAX_RERANK_TOKENS, 512);
        assert_eq!(RERANK_BATCH_SIZE, 4);
    }

    #[test]
    fn reranker_pair_encoding_truncates_to_max_rerank_tokens() {
        let raw = r#"{
            "added_tokens": [
                {"id": 0, "content": "<s>", "special": true},
                {"id": 1, "content": "<pad>", "special": true},
                {"id": 2, "content": "</s>", "special": true},
                {"id": 3, "content": "<unk>", "special": true}
            ],
            "pre_tokenizer": {
                "type": "Metaspace",
                "replacement": "▁",
                "add_prefix_space": true,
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
                    ["▁тест", -1.0],
                    ["▁фраза", -1.1]
                ]
            }
        }"#;
        let tok = UnigramTokenizer::from_json_str(raw).expect("валидный тестовый словарь");
        let long_doc = vec!["фраза"; 700].join(" ");
        let ids = tok.encode_pair("тест", &long_doc, MAX_RERANK_TOKENS);
        assert_eq!(ids.len(), MAX_RERANK_TOKENS);
        assert_eq!(ids.first().copied(), Some(0));
        assert_eq!(ids.last().copied(), Some(2));
    }
}
