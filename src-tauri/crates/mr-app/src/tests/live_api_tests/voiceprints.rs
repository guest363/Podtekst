use super::*;

#[test]
fn voiceprint_save_with_embedding_and_audio_keeps_metadata_fallback() {
    let srv = TestServer::start("vp-meta", "rec");
    let wav = srv.save_dir.join("sample.wav");
    mr_audio::write_mono_wav(&wav, &vec![0.1f32; 16_000], 16_000).unwrap();
    let emb: Vec<f64> = (0..mr_ml::EMBEDDING_DIM)
        .map(|i| i as f64 / mr_ml::EMBEDDING_DIM as f64)
        .collect();
    let (st, v) = srv.post(
        "/api/voiceprints/save",
        json!({
            "name": "Тестовый Метаданные",
            "embedding": emb,
            "audio_file": "sample.wav",
            "sample_start": 0.0,
            "sample_end": 1.0,
            "old_name": "",
        }),
    );
    assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
    let vp: Value = serde_json::from_str(
        &std::fs::read_to_string(srv.env.path().join("packs/default/voiceprints.json")).unwrap(),
    )
    .unwrap();
    assert!(vp["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["name"] == "Тестовый Метаданные"
            && p["prototypes"].as_array().is_some_and(|a| !a.is_empty())));
}
