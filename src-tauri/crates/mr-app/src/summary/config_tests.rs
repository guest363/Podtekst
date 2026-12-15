use super::*;

#[test]
fn old_config_without_new_fields_loads() {
    let s: Settings = serde_json::from_str(r#"{"auto_suggest":false,"detail":"short"}"#).unwrap();
    assert!(!s.auto_suggest);
    assert_eq!(s.detail, mr_summarize::Detail::Short);
    assert_eq!(s.classifier, ClassifierMode::Heuristic);
    assert!(s.enabled);
    assert!(s.default_preset.is_none());
    assert_eq!(s.gpu, GpuMode::Auto);
    assert_eq!(s.profile, SummaryProfile::Compact);
    assert_eq!(
        summary_model_for(SummaryProfile::Compact).id,
        COMPACT_MODEL_ID
    );
    assert_eq!(
        summary_model_for(SummaryProfile::Quality).id,
        QUALITY_MODEL_ID
    );
    assert_eq!(
        SummaryProfile::parse("quality"),
        Some(SummaryProfile::Quality)
    );
    assert_eq!(SummaryProfile::parse("unknown"), None);
}

#[test]
fn context_and_ram_scale_by_system_memory() {
    let _env = crate::TempDataDir::new("summary-config-scale");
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
    assert_eq!(
        context_tokens_for_profile(SummaryProfile::Quality, Some(32_768), Some(false)),
        CONTEXT_QUALITY_TOKENS
    );
    assert_eq!(
        context_tokens_for_profile(SummaryProfile::Quality, Some(24_576), Some(true)),
        CONTEXT_QUALITY_TOKENS
    );
    assert_eq!(
        context_tokens_for_profile(SummaryProfile::Compact, Some(32_768), Some(false)),
        CONTEXT_HIGH_RAM_TOKENS
    );
}

#[test]
fn env_override_is_not_persisted_by_settings_update() {
    let mut env = crate::TempDataDir::new("summary-config");
    env.set_var("SUMMARY_CLASSIFIER_MODE", "manual_only");
    env.set_var("PODTEKST_SUMMARY_ENABLED", "0");
    assert_eq!(load().classifier, ClassifierMode::ManualOnly);
    assert!(!load().enabled);
    super::super::catalog::update_settings(&serde_json::json!({"detail": "short"}))
        .expect("settings update");
    env.remove_var("SUMMARY_CLASSIFIER_MODE");
    env.remove_var("PODTEKST_SUMMARY_ENABLED");
    let loaded = load();
    assert_eq!(
        loaded.classifier,
        ClassifierMode::Heuristic,
        "env закреплён"
    );
    assert!(loaded.enabled, "env enabled закреплён");
    assert_eq!(loaded.detail, mr_summarize::Detail::Short);
}
