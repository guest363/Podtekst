use std::collections::HashMap;
use std::path::Path;

use super::accel::SessionProfile;
use super::session::{OrtSession, ShapeDataI64};
use super::unigram::UnigramTokenizer;

pub const MAX_RERANK_TOKENS: usize = 8192;
const RERANK_BATCH_SIZE: usize = 16;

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

        let mut scores = Vec::with_capacity(pairs.len());
        let pad_id = self.tokenizer.pad_id();

        for chunk in pairs.chunks(RERANK_BATCH_SIZE) {
            let encoded: Vec<Vec<i64>> = chunk
                .iter()
                .map(|(q, d)| self.tokenizer.encode_pair(q, d, MAX_RERANK_TOKENS))
                .collect();
            let max_seq = encoded.iter().map(Vec::len).max().unwrap_or(1).max(1);
            let batch_size = encoded.len();

            let mut input_ids = vec![pad_id; batch_size * max_seq];
            let mut attention_mask = vec![0_i64; batch_size * max_seq];
            for (row, tokens) in encoded.iter().enumerate() {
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
            scores.extend(values);
        }

        Ok(scores)
    }
}

fn resolve_name(names: &[String], expected: &str) -> Option<String> {
    names.iter().find(|name| name.as_str() == expected).cloned()
}

#[cfg(test)]
mod tests {
    use super::BgeReranker;
    use std::path::Path;

    #[test]
    fn missing_dir_fails_with_clear_message() {
        let missing = Path::new("/tmp/nonexistent-podtekst-reranker-dir");
        let err = BgeReranker::load(missing)
            .err()
            .expect("ошибка отсутствующей модели");
        assert!(err.contains("model_int8.onnx"));
    }
}
