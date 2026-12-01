use std::path::PathBuf;
#[cfg(test)]
use std::sync::Mutex;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::SummaryJobError;
use crate::config::app_data_dir;

pub const RECOMMENDED_RAM_MB: u64 = 16384;
pub const MAX_CHARS: usize = 180_000;
pub const MAX_SECONDS: u64 = 7200;
pub const WARN_CHARS: usize = 400;
pub const RUNTIME_COMMIT: &str = "fd27b2034";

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

pub fn context_tokens() -> u32 {
    summary_model().context_tokens
}

pub fn estimate_peak_mb() -> u64 {
    summary_model().ram_mb
}

pub fn required_free_mb() -> u64 {
    summary_model().required_free_mb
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

    /// Пороги памяти откалиброваны замером (VmHWM): менять их можно только
    /// вместе с новым замером, поэтому они закреплены тестом.
    #[test]
    fn model_facts_come_from_manifest_and_stay_calibrated() {
        let entry = summary_model();
        assert_eq!(model_id(), entry.id);
        assert_eq!(model_file(), "Q5_K_M.gguf");
        assert_eq!(model_quant(), "Q5_K_M");
        assert_eq!(model_sha256(), entry.files[0].sha256);
        assert_eq!(model_sha256().len(), 64);
        assert_eq!(context_tokens(), 16384);
        assert_eq!(estimate_peak_mb(), 5530);
        assert_eq!(required_free_mb(), 6656);
        assert_eq!(min_system_ram_mb(), 12288);
        assert_eq!(model_title(), entry.title);
        assert_eq!(model_title_en(), entry.title_en);
        assert_eq!(min_system_ram_mb(), entry.min_system_ram_mb);
        assert!(entry.order > 0, "у модели есть порядок версии");
        assert!(!entry.upstream.revision.is_empty(), "ревизия закреплена");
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
