use std::path::PathBuf;
#[cfg(test)]
use std::sync::Mutex;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::SummaryJobError;
use crate::config::app_data_dir;

pub const RECOMMENDED_RAM_MB: u64 = 16384;
// На 16 ГБ и на встроенной графике (UMA) держим безопасный 16K контекст:
// 81K-131K переполняли Vulkan UMA (13.4 GiB) и RSS CPU (12.7 GiB).
pub const CONTEXT_STANDARD_RAM_TOKENS: u32 = 16_384;
pub const CONTEXT_HIGH_RAM_TOKENS: u32 = 32_768;
pub const CPU_FALLBACK_LOW_RAM_TOKENS: u32 = 8_192;
pub const MAX_CHARS: usize = 180_000;
pub const MAX_SECONDS: u64 = 7200;
pub const WARN_CHARS: usize = 400;
pub const RUNTIME_COMMIT: &str = "fd27b2034";
// Консервативная оценка KV для гибридной архитектуры Qwen3.5-9B (линейные слои
// внимания с фиксированным состоянием и 8 слоёв с полным вниманием при q8_0-кэше).
const KV_BYTES_PER_TOKEN_Q8: u64 = 32_768;
const PEAK_HEADROOM_MB: u64 = 2048;

fn summary_model() -> &'static mr_models::ModelEntry {
    static ENTRY: OnceLock<&'static mr_models::ModelEntry> = OnceLock::new();
    ENTRY.get_or_init(|| {
        mr_models::bundled()
            .models
            .iter()
            .find(|m| m.kind == "summary")
            .expect("манифест содержит модель итогов")
    })
}

pub fn model_id() -> &'static str {
    &summary_model().id
}

pub fn model_file() -> &'static str {
    summary_file().filename.as_str()
}

pub fn model_quant() -> &'static str {
    &summary_model().quant
}

pub fn model_title() -> &'static str {
    &summary_model().title
}

pub fn model_title_en() -> &'static str {
    let entry = summary_model();
    if entry.title_en.is_empty() {
        &entry.title
    } else {
        &entry.title_en
    }
}

pub fn min_system_ram_mb() -> u64 {
    summary_model().min_system_ram_mb
}

pub fn model_sha256() -> &'static str {
    summary_file().sha256.as_str()
}

pub fn context_tokens_for_ram_mb_and_uma(
    total_mb: Option<u64>,
    integrated_uma: Option<bool>,
) -> u32 {
    if integrated_uma == Some(true) {
        // На встроенной графике (UMA) память делится с ОС, поэтому ограничиваемся
        // 16K токенами, чтобы не провоцировать просадку памяти и сбои драйвера.
        return CONTEXT_STANDARD_RAM_TOKENS;
    }
    match total_mb {
        Some(mb) if mb > RECOMMENDED_RAM_MB => CONTEXT_HIGH_RAM_TOKENS,
        _ => CONTEXT_STANDARD_RAM_TOKENS,
    }
}

#[cfg(test)]
pub fn context_tokens_for_ram_mb(total_mb: Option<u64>) -> u32 {
    context_tokens_for_ram_mb_and_uma(total_mb, None)
}

pub fn context_tokens() -> u32 {
    let total_mb = crate::sysmem::total_bytes().map(|b| b / (1024 * 1024));
    context_tokens_for_ram_mb_and_uma(total_mb, super::gpu::cached_integrated_uma())
}

pub fn estimate_peak_mb_for(n_ctx: u32) -> u64 {
    let base = summary_model();
    let base_ctx = u64::from(base.context_tokens.max(1));
    let base_kv_mb = (base_ctx * KV_BYTES_PER_TOKEN_Q8).div_ceil(1024 * 1024);
    let static_mb = base.ram_mb.saturating_sub(base_kv_mb);
    let target_kv_mb = (u64::from(n_ctx) * KV_BYTES_PER_TOKEN_Q8).div_ceil(1024 * 1024);
    static_mb + target_kv_mb
}

pub fn required_free_mb_for(n_ctx: u32) -> u64 {
    let base = summary_model();
    // Сохраняем запас вычислительных буферов относительно оценки KV при росте n_ctx.
    let margin = base.required_free_mb.saturating_sub(base.ram_mb);
    estimate_peak_mb_for(n_ctx)
        .saturating_add(margin)
        .max(base.required_free_mb)
}

pub fn peak_limit_mb_for(n_ctx: u32) -> u64 {
    estimate_peak_mb_for(n_ctx)
        .saturating_add(PEAK_HEADROOM_MB)
        .max(summary_model().required_free_mb)
}

pub fn cpu_fallback_context_tokens_for(current_ctx: u32, available_mb: Option<u64>) -> u32 {
    // После сбоя GPU резервный запуск на CPU нельзя стартовать с раздутым контекстом,
    // иначе RSS процесса уходит к десяткам гигабайт.
    let capped = current_ctx.min(CONTEXT_STANDARD_RAM_TOKENS);
    match available_mb {
        Some(avail) if avail < required_free_mb_for(capped) => {
            capped.min(CPU_FALLBACK_LOW_RAM_TOKENS)
        }
        _ => capped,
    }
}

pub fn cpu_fallback_context_tokens(current_ctx: u32) -> u32 {
    let available_mb = crate::sysmem::available_bytes().map(|b| b / (1024 * 1024));
    cpu_fallback_context_tokens_for(current_ctx, available_mb)
}

pub fn estimate_peak_mb() -> u64 {
    estimate_peak_mb_for(context_tokens())
}

pub fn required_free_mb() -> u64 {
    required_free_mb_for(context_tokens())
}

fn reranker_model() -> Option<&'static mr_models::ModelEntry> {
    static ENTRY: OnceLock<Option<&'static mr_models::ModelEntry>> = OnceLock::new();
    *ENTRY.get_or_init(|| {
        mr_models::bundled()
            .models
            .iter()
            .find(|m| m.kind == "reranker")
    })
}

pub fn reranker_id() -> &'static str {
    reranker_model()
        .map(|m| m.id.as_str())
        .unwrap_or("sum-bge-reranker-v2-m3-int8")
}

pub fn reranker_required_free_mb() -> u64 {
    reranker_model()
        .map(|m| m.required_free_mb)
        .filter(|&v| v > 0)
        .unwrap_or(1200)
}

fn summary_file() -> &'static mr_models::ModelFile {
    summary_model()
        .files
        .first()
        .expect("у модели итогов есть файл весов")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClassifierMode {
    Heuristic,
    ManualOnly,
}

impl ClassifierMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Heuristic => "heuristic",
            Self::ManualOnly => "manual_only",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "heuristic" => Some(Self::Heuristic),
            "manual_only" => Some(Self::ManualOnly),
            _ => None,
        }
    }
}

/// По умолчанию — эвристика; `manual_only` остаётся операторским откатом
/// после провала на отложенной выборке, а не дефолтом.
fn default_classifier() -> ClassifierMode {
    ClassifierMode::Heuristic
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuMode {
    Auto,
    Off,
}

impl GpuMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

fn default_gpu() -> GpuMode {
    GpuMode::Auto
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default = "default_true")]
    pub auto_suggest: bool,
    #[serde(default)]
    pub default_preset: Option<String>,
    #[serde(default = "default_detail")]
    pub detail: mr_summarize::Detail,
    #[serde(default = "default_classifier")]
    pub classifier: ClassifierMode,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_gpu")]
    pub gpu: GpuMode,
}

fn default_detail() -> mr_summarize::Detail {
    mr_summarize::Detail::Normal
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            auto_suggest: true,
            default_preset: None,
            detail: default_detail(),
            classifier: default_classifier(),
            enabled: true,
            gpu: default_gpu(),
        }
    }
}

impl Settings {
    pub fn public_json(&self) -> serde_json::Value {
        serde_json::json!({
            "auto_suggest": self.auto_suggest,
            "default_preset": self.default_preset,
            "detail": self.detail,
            "gpu": self.gpu.as_str(),
        })
    }
}

#[cfg(test)]
static TEST_CONFIG_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn config_path() -> PathBuf {
    #[cfg(test)]
    if let Some(path) = TEST_CONFIG_PATH
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        return path.clone();
    }
    app_data_dir().join("summary-config.json")
}

#[cfg(test)]
fn set_test_config_path(path: Option<PathBuf>) {
    *TEST_CONFIG_PATH.lock().unwrap_or_else(|e| e.into_inner()) = path;
}

/// Сохранённые настройки без env-оверрайдов: их и только их пишем в файл, иначе
/// временный `PODTEKST_SUMMARY_ENABLED=0` закрепляется навсегда.
pub(crate) fn stored() -> Settings {
    std::fs::read_to_string(config_path())
        .ok()
        .and_then(|text| serde_json::from_str::<Settings>(&text).ok())
        .unwrap_or_default()
}

pub fn load() -> Settings {
    let stored = stored();
    let classifier = std::env::var("SUMMARY_CLASSIFIER_MODE")
        .ok()
        .and_then(|value| ClassifierMode::parse(&value))
        .unwrap_or(stored.classifier);
    let enabled = match std::env::var("PODTEKST_SUMMARY_ENABLED") {
        Ok(value) => value.trim() != "0" && !value.eq_ignore_ascii_case("false"),
        Err(_) => stored.enabled,
    };
    Settings {
        classifier,
        enabled,
        ..stored
    }
}

pub fn save(settings: &Settings) -> Result<(), SummaryJobError> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| SummaryJobError::Internal(e.to_string()))?;
    }
    let text = serde_json::to_string_pretty(settings)
        .map_err(|e| SummaryJobError::Internal(e.to_string()))?;
    crate::fsutil::write_atomic(&path, text.as_bytes())
        .map_err(|e| SummaryJobError::Internal(e.to_string()))
}

pub fn enabled() -> bool {
    load().enabled
}

#[cfg(test)]
mod tests {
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
        let s: Settings =
            serde_json::from_str(r#"{"auto_suggest":false,"detail":"short"}"#).unwrap();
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

    /// Базовые факты манифеста (16K) и расчётные профили 16K/32K по ОЗУ.
    #[test]
    fn model_facts_come_from_manifest_and_stay_calibrated() {
        let entry = summary_model();
        assert_eq!(model_id(), "sum-qwen35-9b-ud-q4kxl");
        assert_eq!(model_id(), entry.id);
        assert_eq!(model_file(), "Qwen3.5-9B-UD-Q4_K_XL.gguf");
        assert_eq!(model_quant(), "UD-Q4_K_XL");
        assert_eq!(model_sha256(), entry.files[0].sha256);
        assert_eq!(model_sha256().len(), 64);
        assert_eq!(entry.context_tokens, 16384);
        assert_eq!(estimate_peak_mb_for(16384), 7168);
        assert_eq!(required_free_mb_for(16384), 8192);
        assert_eq!(min_system_ram_mb(), 16384);
        assert_eq!(model_title(), entry.title);
        assert_eq!(model_title_en(), entry.title_en);
        assert_eq!(min_system_ram_mb(), entry.min_system_ram_mb);
        assert!(entry.order > 0, "у модели есть порядок версии");
        assert!(!entry.upstream.revision.is_empty(), "ревизия закреплена");
    }

    #[test]
    fn context_and_ram_scale_by_system_memory() {
        assert_eq!(context_tokens_for_ram_mb(None), 16_384);
        assert_eq!(context_tokens_for_ram_mb(Some(12_288)), 16_384);
        assert_eq!(context_tokens_for_ram_mb(Some(16_384)), 16_384);
        assert_eq!(context_tokens_for_ram_mb(Some(16_385)), 32_768);
        assert_eq!(context_tokens_for_ram_mb(Some(32_768)), 32_768);
        assert_eq!(
            context_tokens_for_ram_mb_and_uma(Some(32_768), Some(true)),
            16_384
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
        set_test_config_path(Some(dir.join("summary-config.json")));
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
        match old_mode {
            Some(value) => std::env::set_var("SUMMARY_CLASSIFIER_MODE", value),
            None => std::env::remove_var("SUMMARY_CLASSIFIER_MODE"),
        }
        match old_enabled {
            Some(value) => std::env::set_var("PODTEKST_SUMMARY_ENABLED", value),
            None => std::env::remove_var("PODTEKST_SUMMARY_ENABLED"),
        }
        set_test_config_path(None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
