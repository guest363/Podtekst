use super::*;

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
