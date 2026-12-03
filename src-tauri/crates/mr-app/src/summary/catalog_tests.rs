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
