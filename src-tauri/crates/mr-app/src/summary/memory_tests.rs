use super::*;

#[test]
fn threads_cap_and_floor() {
    assert_eq!(threads(1), 2);
    assert_eq!(threads(4), 4);
    assert_eq!(threads(8), 8);
    assert_eq!(threads(20), 8);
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
