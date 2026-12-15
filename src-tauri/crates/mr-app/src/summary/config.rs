use std::path::PathBuf;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::SummaryJobError;
use crate::config::app_data_dir;

pub const RECOMMENDED_RAM_MB: u64 = 16384;
pub const QUALITY_RAM_THRESHOLD_MB: u64 = 24_576;
pub const COMPACT_MODEL_ID: &str = "sum-qwen35-9b-ud-q4kxl";
pub const QUALITY_MODEL_ID: &str = "sum-qwen4-35b-ud-q4km";
// На 16 ГБ и на встроенной графике (UMA) держим безопасный 16K контекст:
// 81K-131K переполняли Vulkan UMA (13.4 GiB) и RSS CPU (12.7 GiB).
pub const CONTEXT_STANDARD_RAM_TOKENS: u32 = 16_384;
pub const CONTEXT_UMA_TOKENS: u32 = 24_576;
pub const CONTEXT_HIGH_RAM_TOKENS: u32 = 32_768;
pub const CONTEXT_QUALITY_TOKENS: u32 = 102_400;
pub const CPU_FALLBACK_LOW_RAM_TOKENS: u32 = 8_192;
pub const MAX_CHARS: usize = 180_000;
pub const MAX_SECONDS: u64 = 7200;
pub const WARN_CHARS: usize = 400;
pub const RUNTIME_COMMIT: &str = "fd27b2034";
// Консервативная оценка KV для гибридной архитектуры Qwen3.5-9B (линейные слои
// внимания с фиксированным состоянием и 8 слоёв с полным вниманием при q8_0-кэше).
const KV_BYTES_PER_TOKEN_Q8: u64 = 32_768;
const PEAK_HEADROOM_MB: u64 = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryProfile {
    #[default]
    Compact,
    Quality,
}

impl SummaryProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Quality => "quality",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "compact" => Some(Self::Compact),
            "quality" => Some(Self::Quality),
            _ => None,
        }
    }

    pub fn model_id(self) -> &'static str {
        match self {
            Self::Compact => COMPACT_MODEL_ID,
            Self::Quality => QUALITY_MODEL_ID,
        }
    }
}

pub fn summary_model_for(profile: SummaryProfile) -> &'static mr_models::ModelEntry {
    let models = &mr_models::bundled().models;
    models
        .iter()
        .find(|m| m.kind == "summary" && m.id == profile.model_id())
        .or_else(|| models.iter().find(|m| m.kind == "summary"))
        .expect("манифест содержит модель итогов")
}

fn summary_model() -> &'static mr_models::ModelEntry {
    summary_model_for(load().profile)
}

pub fn quality_profile_supported() -> bool {
    if !super::runtime_locator::strata_supported() {
        return false;
    }
    let total_mb = crate::sysmem::total_bytes().map(|b| b / (1024 * 1024));
    total_mb.is_some_and(|mb| mb >= QUALITY_RAM_THRESHOLD_MB)
        && super::gpu::cached_integrated_uma() != Some(true)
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
        // На встроенной графике (UMA) память делится с ОС. 24K: KV q8_0 ≈ 0.8 ГБ,
        // веса и буферы укладываются в лимит UMA 13.4 GiB (обрывы наблюдались на
        // 81-131K токенов, 24K живьём не подводил).
        return CONTEXT_UMA_TOKENS;
    }
    match total_mb {
        Some(mb) if mb > RECOMMENDED_RAM_MB => CONTEXT_HIGH_RAM_TOKENS,
        _ => CONTEXT_STANDARD_RAM_TOKENS,
    }
}

pub fn context_tokens_for_profile(
    profile: SummaryProfile,
    total_mb: Option<u64>,
    integrated_uma: Option<bool>,
) -> u32 {
    if profile == SummaryProfile::Quality {
        return CONTEXT_QUALITY_TOKENS;
    }
    context_tokens_for_ram_mb_and_uma(total_mb, integrated_uma)
}

pub fn context_tokens() -> u32 {
    let total_mb = crate::sysmem::total_bytes().map(|b| b / (1024 * 1024));
    context_tokens_for_profile(
        load().profile,
        total_mb,
        super::gpu::cached_integrated_uma(),
    )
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
    #[serde(default)]
    pub profile: SummaryProfile,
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
            profile: SummaryProfile::default(),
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
            "profile": self.profile.as_str(),
        })
    }
}

pub fn config_path() -> PathBuf {
    app_data_dir().join("summary-config.json")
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
#[path = "config_tests.rs"]
mod tests;
