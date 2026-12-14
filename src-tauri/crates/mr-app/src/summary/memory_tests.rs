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

#[test]
fn precheck_ram_enforces_compact_and_allows_quality_gpu_offload() {
    assert!(matches!(
        check_precheck_ram(
            config::SummaryProfile::Compact,
            Some(4096),
            Some(3000),
            8192,
            6000,
            16_384
        ),
        Err(MemoryError::LowSystem { total_mb: 4096 })
    ));
    assert!(matches!(
        check_precheck_ram(
            config::SummaryProfile::Compact,
            Some(16_384),
            Some(3000),
            8192,
            6000,
            16_384
        ),
        Err(MemoryError::LowFree { .. })
    ));
    assert!(matches!(
        check_precheck_ram(
            config::SummaryProfile::Quality,
            Some(16_384),
            Some(12_000),
            24_576,
            16_384,
            32_768
        ),
        Err(MemoryError::LowSystem { total_mb: 16_384 })
    ));
    assert!(check_precheck_ram(
        config::SummaryProfile::Quality,
        Some(32_768),
        Some(10_000),
        24_576,
        16_384,
        32_768
    )
    .is_ok());
}
