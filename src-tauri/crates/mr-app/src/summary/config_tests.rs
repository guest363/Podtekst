use super::*;

#[test]
fn default_is_heuristic_not_manual_only() {
    assert_eq!(
        Settings::default().classifier,
        ClassifierMode::Heuristic,
        "D15: manual_only не дефолт"
    );
}

#[test]
fn old_config_without_new_fields_loads() {
    let s: Settings = serde_json::from_str(r#"{"auto_suggest":false,"detail":"short"}"#).unwrap();
    assert!(!s.auto_suggest);
    assert_eq!(s.detail, mr_summarize::Detail::Short);
    assert_eq!(s.classifier, ClassifierMode::Heuristic);
    assert!(s.enabled);
    assert!(s.default_preset.is_none());
    assert_eq!(s.gpu, GpuMode::Auto);
}

#[test]
fn public_settings_match_dto() {
    let value = Settings::default().public_json();
    assert_eq!(value["detail"], "normal");
    assert_eq!(value["auto_suggest"], true);
    assert_eq!(value["gpu"], "auto");
    assert!(value.get("classifier").is_none());
}

#[test]
fn gpu_mode_parses_only_known_values() {
    assert_eq!(GpuMode::parse("auto"), Some(GpuMode::Auto));
    assert_eq!(GpuMode::parse(" OFF "), Some(GpuMode::Off));
    assert_eq!(GpuMode::parse("cuda"), None);
}

#[test]
fn model_manifest_entry_is_valid() {
    let entry = summary_model();
    assert!(!model_id().is_empty());
    assert!(!model_file().is_empty());
    assert_eq!(model_sha256().len(), 64);
    assert!(entry.context_tokens > 0);
    assert!(min_system_ram_mb() > 0);
}

#[test]
fn context_and_ram_scale_by_system_memory() {
    assert_eq!(context_tokens_for_ram_mb_and_uma(None, None), 16_384);
    assert_eq!(
        context_tokens_for_ram_mb_and_uma(Some(12_288), None),
        16_384
    );
    assert_eq!(
        context_tokens_for_ram_mb_and_uma(Some(16_384), None),
        16_384
    );
    assert_eq!(
        context_tokens_for_ram_mb_and_uma(Some(16_385), None),
        32_768
    );
    assert_eq!(
        context_tokens_for_ram_mb_and_uma(Some(32_768), Some(true)),
        24_576
    );
    assert_eq!(
        context_tokens_for_ram_mb_and_uma(Some(32_768), Some(false)),
        32_768
    );
    assert!(estimate_peak_mb_for(32_768) > estimate_peak_mb_for(16_384));
    assert!(required_free_mb_for(32_768) > required_free_mb_for(16_384));
    assert!(peak_limit_mb_for(16_384) > estimate_peak_mb_for(16_384));
    assert!(peak_limit_mb_for(32_768) > estimate_peak_mb_for(32_768));
    assert_eq!(
        cpu_fallback_context_tokens_for(32_768, Some(10_000)),
        16_384
    );
    assert_eq!(cpu_fallback_context_tokens_for(32_768, Some(4_000)), 8_192);
    assert_eq!(cpu_fallback_context_tokens_for(131_072, None), 16_384);
}

#[test]
fn env_override_is_not_persisted_by_settings_update() {
    let _guard = crate::TEST_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let old_dir = std::env::var_os("MEETING_RECORDER_DATA_DIR");
    let old_mode = std::env::var_os("SUMMARY_CLASSIFIER_MODE");
    let old_enabled = std::env::var_os("PODTEKST_SUMMARY_ENABLED");
    let dir = std::env::temp_dir().join(format!(
        "mr-summary-config-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("MEETING_RECORDER_DATA_DIR", &dir);
    std::env::set_var("SUMMARY_CLASSIFIER_MODE", "manual_only");
    std::env::set_var("PODTEKST_SUMMARY_ENABLED", "0");
    assert_eq!(load().classifier, ClassifierMode::ManualOnly);
    assert!(!load().enabled);
    super::super::catalog::update_settings(&serde_json::json!({"detail": "short"}))
        .expect("settings update");
    std::env::remove_var("SUMMARY_CLASSIFIER_MODE");
    std::env::remove_var("PODTEKST_SUMMARY_ENABLED");
    let loaded = load();
    assert_eq!(
        loaded.classifier,
        ClassifierMode::Heuristic,
        "env закреплён"
    );
    assert!(loaded.enabled, "env enabled закреплён");
    assert_eq!(loaded.detail, mr_summarize::Detail::Short);
    match old_dir {
        Some(value) => std::env::set_var("MEETING_RECORDER_DATA_DIR", value),
        None => std::env::remove_var("MEETING_RECORDER_DATA_DIR"),
    }
    match old_mode {
        Some(value) => std::env::set_var("SUMMARY_CLASSIFIER_MODE", value),
        None => std::env::remove_var("SUMMARY_CLASSIFIER_MODE"),
    }
    match old_enabled {
        Some(value) => std::env::set_var("PODTEKST_SUMMARY_ENABLED", value),
        None => std::env::remove_var("PODTEKST_SUMMARY_ENABLED"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}
