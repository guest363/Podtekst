use super::*;

#[test]
fn verified_sha_is_cached_and_rechecks_changed_file() {
    let dir = std::env::temp_dir().join(format!(
        "mr-model-sha-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("model.gguf");
    std::fs::write(&path, b"abcdef").unwrap();
    let first = verified_model_sha(&path).expect("sha");
    assert_eq!(
        first,
        hex(&Sha256::digest(b"abcdef")),
        "sha не совпал с файлом"
    );
    assert_eq!(verified_model_sha(&path).as_deref(), Some(first.as_str()));
    std::fs::write(&path, b"abcdef-longer").unwrap();
    let second = verified_model_sha(&path).expect("sha");
    assert_ne!(first, second, "кэш не заметил новый файл");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sha_sidecar_survives_restart_and_rejects_stale_file() {
    let dir = std::env::temp_dir().join(format!(
        "mr-model-sidecar-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("model.gguf");
    std::fs::write(&path, b"abcdef").unwrap();
    let sha = verified_model_sha(&path).expect("sha");
    let meta = std::fs::metadata(&path).unwrap();
    let mtime = meta.modified().unwrap();
    assert_eq!(
        read_sha_sidecar(&path, meta.len(), mtime).as_deref(),
        Some(sha.as_str()),
        "sidecar должен пережить перезапуск"
    );
    assert!(
        read_sha_sidecar(&path, meta.len() + 1, mtime).is_none(),
        "другой размер — другой файл"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn embedder_dir_prefers_env_then_manifest_then_kb_embedder() {
    let mut env = crate::TempDataDir::new("embedder-dir");
    env.remove_var("MR_KB_EMBEDDER_DIR");
    env.remove_var("PODTEKST_KB_EMBEDDER_DIR");

    let app_data = env.path().to_path_buf();
    let models_root = mr_models::models_dir(&app_data);
    let manifest = mr_models::ModelsManifest {
        manifest_version: 2,
        updated_at: String::new(),
        models: vec![mr_models::ModelEntry {
            id: "kb-frida-int8".to_string(),
            title: "FRIDA".to_string(),
            version: "1.0".to_string(),
            order: 9,
            upstream: mr_models::Upstream {
                kind: "hf".to_string(),
                repo: "guest363/frida-onnx-int8".to_string(),
                revision: "abc".to_string(),
                version: "1.0".to_string(),
            },
            files: vec![
                mr_models::ModelFile {
                    filename: "model_int8.onnx".to_string(),
                    url_hf: "https://huggingface.co/r/x/resolve/abc/model_int8.onnx".to_string(),
                    mirrors: vec![],
                    size_bytes: 3,
                    sha256: "a".repeat(64),
                    optional: false,
                },
                mr_models::ModelFile {
                    filename: "tokenizer.json".to_string(),
                    url_hf: "https://huggingface.co/r/x/resolve/abc/tokenizer.json".to_string(),
                    mirrors: vec![],
                    size_bytes: 2,
                    sha256: "b".repeat(64),
                    optional: false,
                },
            ],
            embedding_space: None,
            embedding_dim: Some(1536),
            license: "MIT".to_string(),
            description: String::new(),
            title_en: String::new(),
            kind: "embedder".to_string(),
            tier: String::new(),
            quant: "INT8".to_string(),
            ram_mb: 0,
            required_free_mb: 0,
            context_tokens: 512,
            min_system_ram_mb: 0,
            license_url: String::new(),
            source_url: String::new(),
        }],
    };

    assert_eq!(embedder_dir_with(&app_data, &manifest), None);

    let fallback_dir = models_root.join("kb-embedder");
    std::fs::create_dir_all(&fallback_dir).unwrap();
    std::fs::write(fallback_dir.join("model.onnx"), b"123").unwrap();
    std::fs::write(fallback_dir.join("tokenizer.json"), b"{}").unwrap();
    assert_eq!(
        embedder_dir_with(&app_data, &manifest),
        Some((fallback_dir.clone(), false))
    );

    let manifest_dir = models_root.join("kb-frida-int8");
    std::fs::create_dir_all(&manifest_dir).unwrap();
    std::fs::write(manifest_dir.join("model_int8.onnx"), b"123").unwrap();
    std::fs::write(manifest_dir.join("tokenizer.json"), b"{}").unwrap();
    assert_eq!(
        embedder_dir_with(&app_data, &manifest),
        Some((manifest_dir.clone(), false))
    );

    let env_dir = app_data.join("custom-embedder");
    std::fs::create_dir_all(&env_dir).unwrap();
    std::fs::write(env_dir.join("model_quantized.onnx"), b"123").unwrap();
    std::fs::write(env_dir.join("tokenizer.json"), b"{}").unwrap();
    env.set_var("MR_KB_EMBEDDER_DIR", &env_dir);
    assert_eq!(
        embedder_dir_with(&app_data, &manifest),
        Some((env_dir, true))
    );
}
