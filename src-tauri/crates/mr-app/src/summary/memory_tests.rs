use super::*;

#[test]
fn threads_cap_and_floor() {
    assert_eq!(threads(1), 2);
    assert_eq!(threads(4), 2);
    assert_eq!(threads(8), 4);
    assert_eq!(threads(20), 6);
    assert_eq!(batch_threads(1), 2);
    assert_eq!(batch_threads(8), 8);
    assert_eq!(batch_threads(20), 12);
}

#[cfg(not(target_os = "android"))]
#[test]
fn uma_low_available_memory_triggers_peak_error() {
    let gib = 1024 * 1024 * 1024;
    assert!(check_peak_with_uma(0, 16_384, Some(true), Some(4 * gib)).is_ok());
    assert!(matches!(
        check_peak_with_uma(0, 16_384, Some(true), Some(256 * 1024 * 1024)),
        Err(MemoryError::Peak { .. })
    ));
    assert!(check_peak_with_uma(0, 16_384, Some(false), Some(256 * 1024 * 1024)).is_ok());
}

#[test]
fn low_system_message_uses_manifest_ram_threshold() {
    let msg = MemoryError::LowSystem { total_mb: 8192 }.user_message();
    assert!(msg.contains("16 ГБ ОЗУ"), "{msg}");
}

#[test]
fn required_free_accounts_for_reranker_when_enabled() {
    let llm_only = required_free_mb_with_reranker(16_384, false);
    let with_rerank = required_free_mb_with_reranker(16_384, true);
    assert!(with_rerank > llm_only);
    assert_eq!(with_rerank - llm_only, config::reranker_required_free_mb());
}
