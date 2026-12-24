mod backend;
mod cache;
pub mod catalog;
pub mod config;
#[cfg(any(debug_assertions, test))]
mod fake;
pub mod gpu;
mod id;
mod job;
pub mod kb;
mod memory;
mod pipeline;
mod process;
pub mod qa;
mod runner;
pub(crate) mod runtime_locator;
mod sidecar;
mod store;
mod stream;
pub mod templates;
mod view;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

pub use catalog::{
    delete_template, model_path, model_ready, model_status, presets_json, settings_view,
    update_settings, upsert_template,
};
pub use gpu::{
    cancel as gpu_cancel, install as gpu_install, remove as gpu_remove, status_json as gpu_status,
};
#[cfg(feature = "onnx")]
pub use job::cancel_for_transcription;
pub use job::{
    active_json, cancel, cancel_for_recording, generate, is_active, status_fields, GenerateInput,
    StartOutcome,
};
pub use view::{classify_view, get_view};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl ApiError {
    pub fn new(status: u16, code: &'static str, message: &str) -> Self {
        Self {
            status,
            code,
            message: message.to_string(),
        }
    }

    fn store(error: store::StoreError) -> Self {
        let message = match &error {
            store::StoreError::NoFile => "Не указан файл.",
            store::StoreError::Outside => "Файл вне папки записей.",
            store::StoreError::NoTranscript => "Расшифровка не найдена.",
            store::StoreError::NoText => "В расшифровке нет текста.",
            store::StoreError::TooShort => "В записи мало текста для итогов.",
            store::StoreError::OutputCapped => "Итоги слишком большие для сохранения.",
            store::StoreError::Io(_) => "Внутренняя ошибка итогов.",
        };
        Self::new(error.status(), error.code(), message)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SummaryJobError {
    Cancelled,
    Timeout,
    ModelLoad,
    Oom,
    InvalidOutput,
    OutputThin,
    OutputCapped,
    BackendCrashed,
    StaleSource,
    SchemaUnsupported,
    NoTranscript,
    NoText,
    TooShort,
    InvalidPreset,
    Internal(String),
}

impl SummaryJobError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Timeout => "timeout",
            Self::ModelLoad => "model_load",
            Self::Oom => "oom",
            Self::InvalidOutput => "invalid_output",
            Self::OutputThin => "output_thin",
            Self::OutputCapped => "output_capped",
            Self::BackendCrashed => "backend_crashed",
            Self::StaleSource => "stale_source",
            Self::SchemaUnsupported => "schema_unsupported",
            Self::NoTranscript => "no_transcript",
            Self::NoText => "no_text",
            Self::TooShort => "too_short",
            Self::InvalidPreset => "invalid_preset",
            Self::Internal(_) => "internal",
        }
    }

    fn retryable(&self) -> bool {
        matches!(
            self,
            Self::Timeout | Self::ModelLoad | Self::Oom | Self::BackendCrashed | Self::Internal(_)
        )
    }
}

static MODEL_GEN: AtomicU64 = AtomicU64::new(0);
static INIT: OnceLock<()> = OnceLock::new();
/// Один слот генератора на итоги и диалог: проверка занятости и захват
/// должны быть атомарны, иначе оба стартуют одновременно и делят sidecar.
pub(super) static GENERATOR_SLOT: Mutex<()> = Mutex::new(());

pub fn init() {
    INIT.get_or_init(|| {
        process::cleanup_orphans();
        sidecar::arm_idle_monitor();
        // Первая проверка SHA-256 модели (~2.4 ГБ, 2–6 с) не должна случаться
        // на HTTP-потоке первого /api/summary: греем кэш в фоне при старте.
        std::thread::spawn(|| {
            if let Some(path) = catalog::model_path() {
                let _ = catalog::verified_model_sha(&path);
            }
        });
    });
}

pub fn shutdown() {
    sidecar::kill_current();
    pipeline::clear_reranker_cache();
}

pub fn invalidate_model_cache() {
    MODEL_GEN.fetch_add(1, Ordering::SeqCst);
}

#[cfg(feature = "onnx")]
pub(crate) fn rename_speaker_in_summary(
    parent: &std::path::Path,
    stem: &str,
    aliases: &[String],
    new_name: &str,
    new_rev: Option<&str>,
) {
    let paths = store::summary_paths(parent, stem, stem.to_string());
    if !paths.json.is_file() {
        return;
    }
    if let Ok(raw) = std::fs::read_to_string(&paths.json) {
        if let Ok(mut artifact) = mr_summarize::artifact::parse_artifact(&raw) {
            if artifact.apply_speaker_rename(aliases, new_name, new_rev) {
                if let Err(err) = store::write(&paths, &artifact) {
                    crate::note!(
                        "summary: не удалось пересохранить итог после переименования спикера: {}",
                        err.code()
                    );
                }
            }
        }
    }
}

pub(super) fn model_generation() -> u64 {
    MODEL_GEN.load(Ordering::SeqCst)
}

pub fn supported() -> bool {
    true
}

pub fn runtime_ready() -> bool {
    if backend::fake_mode().is_some() {
        return true;
    }
    if config::load().profile == config::SummaryProfile::Quality {
        return runtime_locator::strata_supported();
    }
    runtime_locator::locate().is_ok()
}

pub fn block_reason(recording: bool) -> Option<&'static str> {
    if recording {
        return Some("recording");
    }
    if transcription_pending() {
        return Some("transcribing");
    }
    if is_active() {
        return Some("busy_summary");
    }
    readiness_reason(headless(), runtime_ready(), model_ready())
}

/// Headless (`--web`) сначала требует runtime: без него скачивание модели
/// не приближает генерацию. Desktop сохраняет прежний порядок.
fn readiness_reason(headless: bool, runtime: bool, model: bool) -> Option<&'static str> {
    if headless && !runtime {
        return Some("runtime_missing");
    }
    if !model {
        return Some("model_missing");
    }
    if !runtime {
        return Some("runtime_missing");
    }
    None
}

fn headless() -> bool {
    !cfg!(feature = "tauri-ui")
}

fn transcription_pending() -> bool {
    #[cfg(feature = "onnx")]
    {
        crate::transcribe::has_pending_work()
    }
    #[cfg(not(feature = "onnx"))]
    {
        false
    }
}

pub fn has_summary(parent: &std::path::Path, stem: &str) -> bool {
    store::has_summary(parent, stem)
}

pub fn system_block() -> Value {
    let status = model_status();
    let model_installed = status.as_ref().map(|m| m.is_installed).unwrap_or(false);
    let runtime = runtime_ready();
    json!({
        "supported": supported(),
        "model_installed": model_installed,
        "runtime": if runtime { "sidecar" } else { "missing" },
        "ready": supported() && model_installed && runtime,
        "has_update": status.map(|m| m.has_update).unwrap_or(false),
    })
}

pub fn ensure_enabled() -> Result<(), ApiError> {
    if !config::enabled() {
        return Err(ApiError::new(
            503,
            "summary_disabled",
            "Итоги отключены в этой сборке.",
        ));
    }
    Ok(())
}

#[cfg(feature = "onnx")]
pub(super) fn activity_start() {
    crate::transcribe::events::start_summary_activity();
}

#[cfg(not(feature = "onnx"))]
pub(super) fn activity_start() {}

#[cfg(feature = "onnx")]
pub(super) fn activity_finish() {
    crate::transcribe::events::finish_summary_activity();
}

#[cfg(not(feature = "onnx"))]
pub(super) fn activity_finish() {}

#[cfg(feature = "onnx")]
pub(super) fn emit_event(event: Value) {
    crate::transcribe::events::emit(event);
}

#[cfg(not(feature = "onnx"))]
pub(super) fn emit_event(_event: Value) {}

#[cfg(test)]
mod tests {
    use super::readiness_reason;

    #[test]
    fn headless_leads_with_runtime_not_model() {
        assert_eq!(
            readiness_reason(true, false, false),
            Some("runtime_missing"),
            "headless без обоих компонентов должен вести к runtime"
        );
        assert_eq!(readiness_reason(false, false, false), Some("model_missing"));
        assert_eq!(readiness_reason(true, true, false), Some("model_missing"));
        assert_eq!(
            readiness_reason(false, false, true),
            Some("runtime_missing")
        );
        assert_eq!(readiness_reason(true, true, true), None);
    }
}
