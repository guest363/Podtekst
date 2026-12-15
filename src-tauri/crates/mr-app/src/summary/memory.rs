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
            Self::Peak { .. } => {
                "Не хватило памяти для модели итогов. Закройте приложения или выберите «Кратко»."
                    .to_string()
            }
        }
    }
}

/// Потоки декодинга LLM: оценка физических P-ядер без SMT/E-ядер (аналогично ORT).
pub fn threads(logical: usize) -> u32 {
    (logical / 2).clamp(2, 6) as u32
}

/// Потоки префилла (`--threads-batch`): батчевые матричные операции масштабируются шире декодинга.
pub fn batch_threads(logical: usize) -> u32 {
    logical.clamp(2, 12) as u32
}

pub fn logical_cores() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

const UMA_CRITICAL_FREE_MB: u64 = 512;

pub fn required_free_mb_with_reranker(context_tokens: u32, include_reranker: bool) -> u64 {
    let base = config::required_free_mb_for(context_tokens);
    if include_reranker {
        base.saturating_add(config::reranker_required_free_mb())
    } else {
        base
    }
}

fn check_precheck_ram(
    profile: config::SummaryProfile,
    total_mb: Option<u64>,
    available_mb: Option<u64>,
    min_system_mb: u64,
    required_mb: u64,
    context_tokens: u32,
) -> Result<(), MemoryError> {
    if let Some(total) = total_mb {
        if total < min_system_mb {
            return Err(MemoryError::LowSystem { total_mb: total });
        }
    }
    if let Some(available) = available_mb {
        if available < required_mb {
            if profile == config::SummaryProfile::Quality {
                // На дискретной GPU часть весов уходит в VRAM и mmap, поэтому
                // MemAvailable ниже оценки полной модели в ОЗУ не фатален.
                log::warn!(
                    target: "summary.memory",
                    available_mb = available,
                    required_mb = required_mb,
                    context_tokens = context_tokens;
                    "ev=summary.memory.low_free_ram_gpu_offload"
                );
            } else {
                return Err(MemoryError::LowFree {
                    available_mb: available,
                    required_mb,
                    context_tokens,
                });
            }
        }
    }
    Ok(())
}

/// Предзапуск: жёсткий total и свободная память. Если тот же sidecar уже
/// загружен, свободную память не проверяем — иначе второй job на 16 ГиБ
/// получал бы low_memory при живом sidecar в RSS.
pub fn precheck(sidecar_loaded: bool) -> Result<GuardInfo, MemoryError> {
    let cores = logical_cores();
    let profile = config::load().profile;
    let total_mb = crate::sysmem::total_bytes().map(|b| b / (1024 * 1024));
    let available_mb = crate::sysmem::available_bytes().map(|b| b / (1024 * 1024));
    let context_tokens =
        config::context_tokens_for_profile(profile, total_mb, super::gpu::cached_integrated_uma());
    let required_mb = config::required_free_mb_for(context_tokens);
    check_precheck_ram(
        profile,
        total_mb,
        (!sidecar_loaded).then_some(available_mb).flatten(),
        config::min_system_ram_mb(),
        required_mb,
        context_tokens,
    )?;
    if !sidecar_loaded {
        if let Some(available) = available_mb {
            let reranker_ready = super::catalog::reranker_dir().is_some();
            let with_reranker = required_free_mb_with_reranker(context_tokens, reranker_ready);
            if reranker_ready && available < with_reranker {
                log::warn!(
                    target: "summary.memory",
                    available_mb = available,
                    required_with_reranker_mb = with_reranker;
                    "ev=summary.memory.reranker_tight"
                );
            }
        }
    }
    Ok(GuardInfo {
        threads: threads(cores),
    })
}

/// Пост-загрузочный пик. Платформы без дешёвого чтения возвращают None,
/// и тогда guard не блокирует (лучше, чем ложный отказ).
pub fn check_peak(pid: u32, n_ctx: u32) -> Result<(), MemoryError> {
    check_peak_with_uma(
        pid,
        n_ctx,
        super::gpu::cached_integrated_uma(),
        crate::sysmem::available_bytes(),
    )
}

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
#[path = "memory_tests.rs"]
mod tests;
