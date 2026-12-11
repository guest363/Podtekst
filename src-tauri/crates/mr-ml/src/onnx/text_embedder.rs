use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::accel::SessionProfile;
use super::session::{OrtSession, ShapeDataI64};
use super::tokenizer::TextTokenizer;

pub const MAX_EMBED_TOKENS: usize = 512;
const EMBED_BATCH_SIZE: usize = 16;
const MODEL_CANDIDATES: [&str; 4] = [
    "frida_int8.onnx",
    "model_int8.onnx",
    "model_quantized.onnx",
    "model.onnx",
];
const TOKENIZER_CANDIDATES: [&str; 2] = ["frida_tokenizer.json", "tokenizer.json"];
const FRIDA_QUERY_PREFIX: &str = "search_query: ";
const FRIDA_DOC_PREFIX: &str = "search_document: ";

/// Локальный ONNX-эмбеддер текстов (CLS-пулинг для `[B, L, D]` и L2-нормализация).
pub struct TextEmbedder {
    session: OrtSession,
    tokenizer: TextTokenizer,
    input_ids_name: String,
    attention_mask_name: String,
    token_type_name: Option<String>,
    output_name: String,
    is_frida: bool,
}

impl TextEmbedder {
    pub fn load(model_dir: &Path) -> Result<Self, String> {
        let model_path = resolve_model_file(model_dir).ok_or_else(|| {
            format!(
                "Не найден файл ONNX-модели эмбеддера в {}",
                model_dir.display()
            )
        })?;
        let tok_path = resolve_tokenizer_file(model_dir).ok_or_else(|| {
            format!(
                "Не найден файл токенизатора эмбеддера в {}",
                model_dir.display()
            )
        })?;
        let tokenizer = TextTokenizer::from_file(&tok_path)?;
        let is_frida = detect_frida_model(model_dir, tokenizer.is_bpe(), tokenizer.vocab_size());
        let session = OrtSession::load_with_profile(&model_path, 0, SessionProfile::CpuOnly)?;

        let input_ids_name = resolve_name(&session.input_names, "input_ids")
            .ok_or_else(|| "Вход input_ids не найден в модели эмбеддера".to_string())?;
        let attention_mask_name = resolve_name(&session.input_names, "attention_mask")
            .ok_or_else(|| "Вход attention_mask не найден в модели эмбеддера".to_string())?;
        let token_type_name = resolve_name(&session.input_names, "token_type_ids");
        let output_name = resolve_name(&session.output_names, "sentence_embedding")
            .or_else(|| resolve_name(&session.output_names, "embedding"))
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
            is_frida,
        })
    }

    pub fn is_frida(&self) -> bool {
        self.is_frida
    }

    pub fn embed_query(&mut self, query: &str) -> Result<Vec<f32>, String> {
        let prepared = format_query_input(self.is_frida, query);
        self.embed_texts(&[prepared.as_ref()])?
            .into_iter()
            .next()
            .ok_or_else(|| "Эмбеддер вернул пустой ответ для запроса".to_string())
    }

    pub fn embed_documents(&mut self, docs: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        if docs.is_empty() {
            return Ok(Vec::new());
        }
        let prepared = format_document_inputs(self.is_frida, docs);
        let refs: Vec<&str> = prepared.iter().map(Cow::as_ref).collect();
        self.embed_texts(&refs)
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
                (shape.clone(), attention_mask),
            );
            if let Some(ref tt_name) = self.token_type_name {
                i64_inputs.insert(tt_name.clone(), (shape, vec![0_i64; batch_size * max_seq]));
            }

            let mut outputs = self.session.run_mixed(HashMap::new(), i64_inputs)?;
            let (out_shape, values) = outputs
                .remove(&self.output_name)
                .ok_or_else(|| format!("Выход {} отсутствует в ответе ORT", self.output_name))?;

            let pooled = pool_and_normalize(&out_shape, &values, batch_size)?;
            for (&orig_idx, vec) in batch.iter().zip(pooled) {
                results[orig_idx] = vec;
            }
        }

        Ok(results)
    }
}

pub(crate) fn resolve_model_file(model_dir: &Path) -> Option<PathBuf> {
    MODEL_CANDIDATES
        .iter()
        .map(|name| model_dir.join(name))
        .find(|p| p.is_file())
}

pub(crate) fn resolve_tokenizer_file(model_dir: &Path) -> Option<PathBuf> {
    TOKENIZER_CANDIDATES
        .iter()
        .map(|name| model_dir.join(name))
        .find(|p| p.is_file())
}

fn format_query_input(is_frida: bool, query: &str) -> Cow<'_, str> {
    if !is_frida || query.starts_with(FRIDA_QUERY_PREFIX) {
        Cow::Borrowed(query)
    } else {
        Cow::Owned(format!("{FRIDA_QUERY_PREFIX}{query}"))
    }
}

fn format_document_inputs<'a>(is_frida: bool, docs: &[&'a str]) -> Vec<Cow<'a, str>> {
    docs.iter()
        .map(|&doc| {
            if !is_frida || doc.starts_with(FRIDA_DOC_PREFIX) {
                Cow::Borrowed(doc)
            } else {
                Cow::Owned(format!("{FRIDA_DOC_PREFIX}{doc}"))
            }
        })
        .collect()
}

fn detect_frida_model(model_dir: &Path, is_bpe: bool, vocab_size: usize) -> bool {
    if model_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.to_ascii_lowercase().contains("frida"))
    {
        return true;
    }
    // BPE-эмбеддер со словарём >80K без config.json однозначно отличает FRIDA от Unigram-моделей.
    if is_bpe && vocab_size > 80_000 {
        return true;
    }
    let config_path = model_dir.join("config.json");
    let Ok(raw) = std::fs::read_to_string(config_path) else {
        return false;
    };
    let Ok(cfg) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    is_frida_config(&cfg)
}

fn is_frida_config(cfg: &serde_json::Value) -> bool {
    if cfg
        .get("model_type")
        .and_then(|v| v.as_str())
        .is_some_and(|t| t.to_ascii_lowercase().contains("t5"))
    {
        return true;
    }
    if cfg
        .get("_name_or_path")
        .and_then(|v| v.as_str())
        .is_some_and(|p| p.to_ascii_lowercase().contains("frida"))
    {
        return true;
    }
    if cfg
        .get("architectures")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .any(|a| a.to_ascii_lowercase().contains("t5"))
        })
    {
        return true;
    }
    cfg.get("vocab_size")
        .and_then(|v| v.as_u64())
        .is_some_and(|sz| sz > 80_000)
}

fn pool_and_normalize(
    out_shape: &[i64],
    values: &[f32],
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
            if *b == batch_size && *seq > 0 && *dim > 0 && values.len() == b * seq * dim =>
        {
            // FRIDA и USER-bge-m3 обучены с CLS-пулингом (первый токен последовательности).
            for row in 0..batch_size {
                let base = row * seq * dim;
                let mut v = values[base..base + dim].to_vec();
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

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("mr-embedder-{tag}-{}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn cls_pooling_picks_first_token_and_normalizes_3d_output() {
        // Батч 2, длина 3, размерность 2: позиции 1..2 не должны влиять на CLS-вектор.
        let values = vec![
            3.0, 4.0, 100.0, 0.0, 0.0, 100.0, 0.0, 5.0, 50.0, 50.0, 10.0, 10.0,
        ];
        let pooled = pool_and_normalize(&[2, 3, 2], &values, 2).unwrap();
        assert_eq!(pooled.len(), 2);
        assert!((pooled[0][0] - 0.6).abs() < 1e-6);
        assert!((pooled[0][1] - 0.8).abs() < 1e-6);
        assert!((pooled[1][0] - 0.0).abs() < 1e-6);
        assert!((pooled[1][1] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn direct_2d_output_is_l2_normalized() {
        let values = vec![6.0, 8.0, 1.0, 0.0];
        let pooled = pool_and_normalize(&[2, 2], &values, 2).unwrap();
        assert!((pooled[0][0] - 0.6).abs() < 1e-6);
        assert!((pooled[0][1] - 0.8).abs() < 1e-6);
        assert!((pooled[1][0] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn rejects_invalid_shapes_and_non_finite_values() {
        assert!(pool_and_normalize(&[1, 1, 2, 2], &[0.0; 4], 1).is_err());
        assert!(pool_and_normalize(&[1, 2], &[f32::NAN, 1.0], 1).is_err());
    }

    #[test]
    fn model_file_priority_prefers_int8_then_quantized_then_fp32() {
        let dir = temp_dir("priority");
        std::fs::write(dir.join("model.onnx"), b"a").unwrap();
        assert_eq!(resolve_model_file(&dir), Some(dir.join("model.onnx")));

        std::fs::write(dir.join("model_quantized.onnx"), b"b").unwrap();
        assert_eq!(
            resolve_model_file(&dir),
            Some(dir.join("model_quantized.onnx"))
        );

        std::fs::write(dir.join("model_int8.onnx"), b"c").unwrap();
        assert_eq!(resolve_model_file(&dir), Some(dir.join("model_int8.onnx")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_frida_and_applies_prefixes() {
        let frida_dir = temp_dir("frida-onnx");
        assert!(detect_frida_model(&frida_dir, false, 100));
        let _ = std::fs::remove_dir_all(&frida_dir);

        let generic_dir = temp_dir("kb-embedder");
        assert!(!detect_frida_model(&generic_dir, false, 46_166));
        assert!(detect_frida_model(&generic_dir, true, 93_651));

        std::fs::write(
            generic_dir.join("config.json"),
            r#"{"model_type":"t5","architectures":["T5EncoderModel"],"vocab_size":93651}"#,
        )
        .unwrap();
        assert!(detect_frida_model(&generic_dir, false, 100));

        std::fs::write(
            generic_dir.join("config.json"),
            r#"{"model_type":"xlm-roberta","vocab_size":46166}"#,
        )
        .unwrap();
        assert!(!detect_frida_model(&generic_dir, false, 46_166));
        let _ = std::fs::remove_dir_all(&generic_dir);

        assert_eq!(format_query_input(true, "тест"), "search_query: тест");
        assert_eq!(
            format_query_input(true, "search_query: тест"),
            "search_query: тест"
        );
        assert_eq!(format_query_input(false, "тест"), "тест");

        let docs_frida = format_document_inputs(true, &["раз", "search_document: два"]);
        assert_eq!(
            docs_frida.iter().map(Cow::as_ref).collect::<Vec<_>>(),
            vec!["search_document: раз", "search_document: два"]
        );
        let docs_plain = format_document_inputs(false, &["раз"]);
        assert_eq!(docs_plain[0].as_ref(), "раз");
    }
}
