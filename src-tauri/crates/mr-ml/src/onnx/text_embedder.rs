use std::collections::HashMap;
use std::path::Path;

use super::accel::SessionProfile;
use super::session::{OrtSession, ShapeDataI64};
use super::unigram::UnigramTokenizer;

pub const MAX_EMBED_TOKENS: usize = 512;
const EMBED_BATCH_SIZE: usize = 16;

/// Локальный ONNX-эмбеддер текстов с mean-pooling и L2-нормализацией.
pub struct TextEmbedder {
    session: OrtSession,
    tokenizer: UnigramTokenizer,
    input_ids_name: String,
    attention_mask_name: String,
    token_type_name: Option<String>,
    output_name: String,
}

impl TextEmbedder {
    pub fn load(model_dir: &Path) -> Result<Self, String> {
        let model_path = ["model_quantized.onnx", "model_int8.onnx", "model.onnx"]
            .iter()
            .map(|name| model_dir.join(name))
            .find(|p| p.is_file())
            .ok_or_else(|| {
                format!(
                    "Не найден файл ONNX-модели эмбеддера в {}",
                    model_dir.display()
                )
            })?;
        let tok_path = model_dir.join("tokenizer.json");
        let tokenizer = UnigramTokenizer::from_file(&tok_path)?;
        let session = OrtSession::load_with_profile(&model_path, 0, SessionProfile::CpuOnly)?;

        let input_ids_name = resolve_name(&session.input_names, "input_ids")
            .ok_or_else(|| "Вход input_ids не найден в модели эмбеддера".to_string())?;
        let attention_mask_name = resolve_name(&session.input_names, "attention_mask")
            .ok_or_else(|| "Вход attention_mask не найден в модели эмбеддера".to_string())?;
        let token_type_name = resolve_name(&session.input_names, "token_type_ids");
        let output_name = resolve_name(&session.output_names, "sentence_embedding")
            .or_else(|| resolve_name(&session.output_names, "last_hidden_state"))
            .or_else(|| session.output_names.first().cloned())
            .ok_or_else(|| "Выходной тензор не найден в модели эмбеддера".to_string())?;

        Ok(Self {
            session,
            tokenizer,
            input_ids_name,
            attention_mask_name,
            token_type_name,
            output_name,
        })
    }

    pub fn embed_texts(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }

        let encoded: Vec<Vec<i64>> = texts
            .iter()
            .map(|t| self.tokenizer.encode_single(t, MAX_EMBED_TOKENS))
            .collect();
        let mut order: Vec<usize> = (0..encoded.len()).collect();
        order.sort_unstable_by_key(|&i| encoded[i].len());

        let mut results: Vec<Vec<f32>> = vec![Vec::new(); texts.len()];
        let pad_id = self.tokenizer.pad_id();

        for batch in order.chunks(EMBED_BATCH_SIZE) {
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
                (shape.clone(), attention_mask.clone()),
            );
            if let Some(ref tt_name) = self.token_type_name {
                i64_inputs.insert(tt_name.clone(), (shape, vec![0_i64; batch_size * max_seq]));
            }

            let mut outputs = self.session.run_mixed(HashMap::new(), i64_inputs)?;
            let (out_shape, values) = outputs
                .remove(&self.output_name)
                .ok_or_else(|| format!("Выход {} отсутствует в ответе ORT", self.output_name))?;

            let pooled = pool_and_normalize(&out_shape, &values, &attention_mask, batch_size)?;
            for (&orig_idx, vec) in batch.iter().zip(pooled) {
                results[orig_idx] = vec;
            }
        }

        Ok(results)
    }
}

fn pool_and_normalize(
    out_shape: &[i64],
    values: &[f32],
    attention_mask: &[i64],
    batch_size: usize,
) -> Result<Vec<Vec<f32>>, String> {
    let dims: Option<Vec<usize>> = out_shape.iter().map(|&d| usize::try_from(d).ok()).collect();
    let mut out = Vec::with_capacity(batch_size);
    match dims.as_deref() {
        Some([b, dim]) if *b == batch_size && *dim > 0 && values.len() == b * dim => {
            for row in 0..batch_size {
                let mut v = values[row * dim..(row + 1) * dim].to_vec();
                l2_normalize(&mut v)?;
                out.push(v);
            }
        }
        Some([b, seq, dim])
            if *b == batch_size
                && *seq > 0
                && *dim > 0
                && values.len() == b * seq * dim
                && attention_mask.len() == b * seq =>
        {
            for row in 0..batch_size {
                let mut v = vec![0.0_f32; *dim];
                let mut count = 0.0_f32;
                for pos in 0..*seq {
                    if attention_mask[row * seq + pos] == 0 {
                        continue;
                    }
                    let base = (row * seq + pos) * dim;
                    for d in 0..*dim {
                        v[d] += values[base + d];
                    }
                    count += 1.0;
                }
                if count > 0.0 {
                    for x in &mut v {
                        *x /= count;
                    }
                }
                l2_normalize(&mut v)?;
                out.push(v);
            }
        }
        _ => {
            return Err(format!(
                "Неподдерживаемая форма выхода эмбеддера: {out_shape:?}"
            ));
        }
    }
    Ok(out)
}

fn l2_normalize(v: &mut [f32]) -> Result<(), String> {
    let mut sum_sq = 0.0_f32;
    for &x in v.iter() {
        if !x.is_finite() {
            return Err("Некорректный нечисловой элемент в векторе эмбеддера".to_string());
        }
        sum_sq += x * x;
    }
    let norm = sum_sq.sqrt();
    if norm > 0.0 {
        for x in v.iter_mut() {
            *x /= norm;
        }
    }
    Ok(())
}

fn resolve_name(names: &[String], expected: &str) -> Option<String> {
    names.iter().find(|name| name.as_str() == expected).cloned()
}
