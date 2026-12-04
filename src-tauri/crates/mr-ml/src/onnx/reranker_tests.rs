use std::path::Path;

use super::super::unigram::UnigramTokenizer;
use super::{BgeReranker, MAX_RERANK_TOKENS};

#[test]
fn missing_dir_fails_with_clear_message() {
    let missing = Path::new("/tmp/nonexistent-podtekst-reranker-dir");
    let err = BgeReranker::load(missing)
        .err()
        .expect("ошибка отсутствующей модели");
    assert!(err.contains("model_int8.onnx"));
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
