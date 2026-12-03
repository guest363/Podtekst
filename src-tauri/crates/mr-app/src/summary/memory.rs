use std::path::Path;

use super::config;

#[derive(Debug, Clone, Copy)]
pub struct GuardInfo {
    pub threads: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryError {
    /// Машина меньше жёсткого минимума из манифеста модели итогов.
    LowSystem { total_mb: u64 },
    /// Свободной памяти меньше `required_mb`; sidecar ещё не загружен.
    LowFree {
        available_mb: u64,
        required_mb: u64,
        context_tokens: u32,
    },
    /// После загрузки пик превысил бюджет — kill, артефакта нет (SSE oom).
    #[cfg(not(target_os = "android"))]
    Peak { peak_mb: u64 },
}

impl MemoryError {
    pub fn user_message(&self) -> String {
        match self {
            Self::LowSystem { .. } => {
                let min_gb = (config::min_system_ram_mb() as f64 / 1024.0).ceil() as u64;
                format!("Не хватает памяти. Нужно не меньше {min_gb} ГБ ОЗУ.")
            }
            Self::LowFree {
                required_mb,
                context_tokens,
                ..
            } => {
                let required_gb = (*required_mb as f64 / 1024.0 * 10.0).ceil() / 10.0;
                let ctx_k = context_tokens / 1024;
                format!(
                    "Не хватает свободной памяти для контекста {ctx_k}K: нужно не меньше {required_gb:.1} ГБ свободно. Закройте приложения и повторите."
                )
            }
            #[cfg(not(target_os = "android"))]
            Self::Peak { .. } => {
                "Не хватило памяти для модели итогов. Закройте приложения или выберите «Кратко»."
                    .to_string()
            }
        }
    }
}

pub fn threads(logical: usize) -> u32 {
    logical.clamp(2, 8) as u32
}

pub fn logical_cores() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

const UMA_CRITICAL_FREE_MB: u64 = 512;

/// Предзапуск: жёсткий total и свободная память. Если тот же sidecar уже
/// загружен, свободную память не проверяем — иначе второй job на 16 ГиБ
/// получал бы low_memory при живом sidecar в RSS.
pub fn precheck(sidecar_loaded: bool) -> Result<GuardInfo, MemoryError> {
    let cores = logical_cores();
    let total_mb = crate::sysmem::total_bytes().map(|b| b / (1024 * 1024));
    let available_mb = crate::sysmem::available_bytes().map(|b| b / (1024 * 1024));
    if let Some(total) = total_mb {
        if total < config::min_system_ram_mb() {
            return Err(MemoryError::LowSystem { total_mb: total });
        }
    }
    if !sidecar_loaded {
        let context_tokens = config::context_tokens_for_ram_mb_and_uma(
            total_mb,
            super::gpu::cached_integrated_uma(),
        );
        let required_mb = config::required_free_mb_for(context_tokens);
        if let Some(available) = available_mb {
            if available < required_mb {
                return Err(MemoryError::LowFree {
                    available_mb: available,
                    required_mb,
                    context_tokens,
                });
            }
        }
        // Память неизвестна — отказывать не за что, поэтому только warning.
    }
    Ok(GuardInfo {
        threads: threads(cores),
    })
}

/// Пост-загрузочный пик. Платформы без дешёвого чтения возвращают None,
/// и тогда guard не блокирует (лучше, чем ложный отказ).
#[cfg(not(target_os = "android"))]
pub fn check_peak(pid: u32, n_ctx: u32) -> Result<(), MemoryError> {
    check_peak_with_uma(
        pid,
        n_ctx,
        super::gpu::cached_integrated_uma(),
        crate::sysmem::available_bytes(),
    )
}

#[cfg(not(target_os = "android"))]
fn check_peak_with_uma(
    pid: u32,
    n_ctx: u32,
    integrated_uma: Option<bool>,
    available_bytes: Option<u64>,
) -> Result<(), MemoryError> {
    let limit_mb = config::peak_limit_mb_for(n_ctx);
    if let Some(peak) = crate::sysmem::peak_mb(pid).map(|peak| peak.round() as u64) {
        if peak > limit_mb {
            return Err(MemoryError::Peak { peak_mb: peak });
        }
    }
    // На встроенной графике (UMA) память драйвера не видна в VmHWM: следим
    // за критическим остатком MemAvailable, чтобы не довести систему до OOM-kill.
    if integrated_uma == Some(true)
        && available_bytes
            .map(|b| b / (1024 * 1024))
            .is_some_and(|free_mb| free_mb < UMA_CRITICAL_FREE_MB)
    {
        return Err(MemoryError::Peak {
            peak_mb: config::estimate_peak_mb_for(n_ctx),
        });
    }
    Ok(())
}

pub fn free_disk_mb(path: &Path) -> Option<u64> {
    fs2::available_space(path).ok().map(|b| b / (1024 * 1024))
}

#[cfg(test)]
mod tests {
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
}
