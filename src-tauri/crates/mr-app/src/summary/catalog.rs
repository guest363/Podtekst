use std::io::Read;
use std::sync::{Mutex, OnceLock};

use mr_summarize::Detail;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::config::{
    self, ClassifierMode, GpuMode, SummaryProfile, MAX_CHARS, MAX_SECONDS, RECOMMENDED_RAM_MB,
    WARN_CHARS,
};
use super::{runtime_ready, ApiError};

pub fn model_status() -> Option<mr_models::ModelStatus> {
    let target_id = config::model_id();
    mr_models::get_models_status(
        &crate::config::app_data_dir(),
        &mr_models::load_bundled_manifest(),
    )
    .into_iter()
    .find(|m| m.kind == "summary" && m.id == target_id)
}

fn summary_models_status_json() -> Vec<Value> {
    let total_mb = crate::sysmem::total_bytes().map(|b| b / (1024 * 1024));
    let integrated = super::gpu::cached_integrated_uma();
    mr_models::get_models_status(
        &crate::config::app_data_dir(),
        &mr_models::load_bundled_manifest(),
    )
    .into_iter()
    .filter(|m| m.kind == "summary")
    .map(|mut status| {
        let profile = if status.id == config::QUALITY_MODEL_ID {
            SummaryProfile::Quality
        } else {
            SummaryProfile::Compact
        };
        let entry = config::summary_model_for(profile);
        let eff_ctx = config::context_tokens_for_profile(profile, total_mb, integrated)
            .min(entry.context_tokens.max(8192));
        status.context_tokens = eff_ctx;
        status.ram_mb = entry.ram_mb;
        status.required_free_mb = entry.required_free_mb;
        status_value(status)
    })
    .collect()
}

pub fn reranker_status() -> Option<mr_models::ModelStatus> {
    mr_models::get_models_status(
        &crate::config::app_data_dir(),
        &mr_models::load_bundled_manifest(),
    )
    .into_iter()
    .find(|m| m.kind == "reranker")
}

fn status_value(status: mr_models::ModelStatus) -> Value {
    json!({
        "id": status.id,
        "tier": status.tier,
        "title": status.title,
        "kind": status.kind,
        "version": status.version,
        "installed_version": status.installed_version,
        "is_installed": status.is_installed,
        "has_update": status.has_update,
        "needs_reinstall": status.needs_reinstall,
        "total_size_bytes": status.total_size_bytes,
        "on_disk_bytes": status.on_disk_bytes,
        "ram_mb": status.ram_mb,
        "required_free_mb": status.required_free_mb,
        "context_tokens": status.context_tokens,
        "license": status.license,
        "license_url": status.license_url,
        "source_url": status.source_url,
    })
}

pub(super) fn model_status_json() -> Option<Value> {
    let mut status = model_status()?;
    let n_ctx = config::context_tokens();
    status.context_tokens = n_ctx;
    status.ram_mb = config::estimate_peak_mb_for(n_ctx);
    status.required_free_mb = config::required_free_mb_for(n_ctx);
    Some(status_value(status))
}

pub(super) fn reranker_status_json() -> Option<Value> {
    Some(status_value(reranker_status()?))
}

pub fn model_ready() -> bool {
    model_path().is_some()
}

struct Verified {
    path: std::path::PathBuf,
    len: u64,
    mtime: std::time::SystemTime,
    generation: u64,
    sha: String,
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// SHA-256 файла модели с кэшем по (путь, размер, mtime). 5.6 ГиБ на каждый
/// job читать нельзя, но подменённый файл обязан изменить mtime/размер.
/// Кэш переживает перезапуск: `<файл>.sha256.json` пишется после первой проверки,
/// иначе каждый старт приложения читал бы модель целиком на HTTP-потоке.
pub fn verified_model_sha(path: &std::path::Path) -> Option<String> {
    static CACHE: OnceLock<Mutex<Option<Verified>>> = OnceLock::new();
    // Один хэш на файл: фоновый прогрев и запрос не должны читать 5.6 ГиБ вдвоём.
    static COMPUTE: Mutex<()> = Mutex::new(());
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    let metadata = std::fs::metadata(path).ok()?;
    let len = metadata.len();
    let mtime = metadata.modified().ok()?;
    let generation = super::model_generation();
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(item) = guard.as_ref() {
            if item.path == path
                && item.len == len
                && item.mtime == mtime
                && item.generation == generation
            {
                return Some(item.sha.clone());
            }
        }
    }
    if let Some(sha) = read_sha_sidecar(path, len, mtime) {
        store_verified(cache, path, len, mtime, generation, sha.clone());
        return Some(sha);
    }
    let _compute = COMPUTE.lock().unwrap_or_else(|e| e.into_inner());
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(item) = guard.as_ref() {
            if item.path == path
                && item.len == len
                && item.mtime == mtime
                && item.generation == generation
            {
                return Some(item.sha.clone());
            }
        }
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buf).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    let sha = hex(&hasher.finalize());
    write_sha_sidecar(path, len, mtime, &sha);
    store_verified(cache, path, len, mtime, generation, sha.clone());
    Some(sha)
}

fn store_verified(
    cache: &Mutex<Option<Verified>>,
    path: &std::path::Path,
    len: u64,
    mtime: std::time::SystemTime,
    generation: u64,
    sha: String,
) {
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(Verified {
        path: path.to_path_buf(),
        len,
        mtime,
        generation,
        sha,
    });
}

fn sha_sidecar_path(path: &std::path::Path) -> std::path::PathBuf {
    path.with_extension("sha256.json")
}

fn mtime_stamp(mtime: std::time::SystemTime) -> u64 {
    mtime
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

fn read_sha_sidecar(
    path: &std::path::Path,
    len: u64,
    mtime: std::time::SystemTime,
) -> Option<String> {
    let text = std::fs::read_to_string(sha_sidecar_path(path)).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    if value.get("len")?.as_u64()? != len || value.get("mtime_ns")?.as_u64()? != mtime_stamp(mtime)
    {
        return None;
    }
    let sha = value.get("sha")?.as_str()?.to_string();
    (sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit())).then_some(sha)
}

fn write_sha_sidecar(path: &std::path::Path, len: u64, mtime: std::time::SystemTime, sha: &str) {
    let body = json!({"len": len, "mtime_ns": mtime_stamp(mtime), "sha": sha});
    let _ = crate::fsutil::write_atomic(&sha_sidecar_path(path), body.to_string().as_bytes());
}

pub fn model_path() -> Option<std::path::PathBuf> {
    for key in ["MR_SUMMARY_MODEL", "PODTEKST_SUMMARY_MODEL"] {
        if let Ok(value) = std::env::var(key) {
            let path = std::path::PathBuf::from(value);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    let dir = mr_models::models_dir(&crate::config::app_data_dir()).join(config::model_id());
    let profile = config::load().profile;
    let entry = config::summary_model_for(profile);
    let all_present = !entry.files.is_empty()
        && entry
            .files
            .iter()
            .filter(|f| !f.optional)
            .all(|f| dir.join(&f.filename).is_file());
    all_present.then(|| dir.join(config::model_file()))
}

pub fn reranker_dir() -> Option<(std::path::PathBuf, bool)> {
    for key in ["MR_SUMMARY_RERANKER_DIR", "PODTEKST_SUMMARY_RERANKER_DIR"] {
        if let Ok(value) = std::env::var(key) {
            let dir = std::path::PathBuf::from(value);
            if has_reranker_files(&dir) {
                return Some((dir, true));
            }
        }
    }
    let dir = mr_models::models_dir(&crate::config::app_data_dir()).join(config::reranker_id());
    has_reranker_files(&dir).then_some((dir, false))
}

fn has_reranker_files(dir: &std::path::Path) -> bool {
    dir.join("model_int8.onnx").is_file() && dir.join("tokenizer.json").is_file()
}

// Каталог эмбеддера читают только индексация и поиск KB (onnx); логику
// выбора каталога проверяют и тесты без onnx.
#[cfg(feature = "onnx")]
pub fn embedder_dir() -> Option<(std::path::PathBuf, bool)> {
    embedder_dir_with(
        &crate::config::app_data_dir(),
        &mr_models::load_bundled_manifest(),
    )
}

#[cfg(any(feature = "onnx", test))]
pub(crate) fn embedder_dir_with(
    app_data: &std::path::Path,
    manifest: &mr_models::ModelsManifest,
) -> Option<(std::path::PathBuf, bool)> {
    for key in ["MR_KB_EMBEDDER_DIR", "PODTEKST_KB_EMBEDDER_DIR"] {
        if let Ok(value) = std::env::var(key) {
            let dir = std::path::PathBuf::from(value);
            if has_embedder_files(&dir) {
                return Some((dir, true));
            }
        }
    }
    let models_root = mr_models::models_dir(app_data);
    if manifest.models.iter().any(|m| m.kind == "embedder") {
        for status in mr_models::get_models_status(app_data, manifest) {
            if status.kind == "embedder" && status.is_installed {
                let dir = models_root.join(&status.id);
                if has_embedder_files(&dir) {
                    return Some((dir, false));
                }
            }
        }
    }
    let dir = models_root.join("kb-embedder");
    has_embedder_files(&dir).then_some((dir, false))
}

#[cfg(any(feature = "onnx", test))]
fn has_embedder_files(dir: &std::path::Path) -> bool {
    let has_model = [
        "frida_int8.onnx",
        "model_int8.onnx",
        "model_quantized.onnx",
        "model.onnx",
    ]
    .iter()
    .any(|f| dir.join(f).is_file());
    let has_tok = ["frida_tokenizer.json", "tokenizer.json"]
        .iter()
        .any(|f| dir.join(f).is_file());
    has_model && has_tok
}

pub fn capabilities() -> Value {
    json!({
        "summary_supported": super::supported(),
        "runtime": if runtime_ready() { "sidecar" } else { "missing" },
        "classifier": config::load().classifier.as_str(),
    })
}

pub fn limits() -> Value {
    json!({
        "max_chars": MAX_CHARS,
        "max_seconds": MAX_SECONDS,
        "min_free_ram_mb": config::required_free_mb(),
        "min_system_ram_mb": config::min_system_ram_mb(),
        "warn_chars": WARN_CHARS,
        "estimate_peak_mb": config::estimate_peak_mb(),
        "recommended_ram_mb": RECOMMENDED_RAM_MB,
    })
}

pub fn all_presets() -> Vec<mr_summarize::Preset> {
    super::templates::load_presets()
}

pub fn resolve_preset(id: &str) -> Option<mr_summarize::Preset> {
    super::templates::find_preset(id)
}

pub fn preset_json(p: &mr_summarize::Preset) -> Value {
    json!({
        "id": p.id,
        "kind": p.kind.as_str(),
        "editable": p.kind == mr_summarize::PresetKind::Custom,
        "label": p.label_ru,
        "short": p.short_ru,
        "caution": p.caution_ru,
        "sections": p.sections.iter().map(|s| s.id.as_ref()).collect::<Vec<_>>(),
        "sections_detail": p.sections.iter().map(|s| json!({
            "id": s.id,
            "title": s.title_ru,
            "hint": s.hint,
            "role": s.role.as_str(),
        })).collect::<Vec<_>>(),
        "role": p.role,
        "domain": p.domain,
        "protocol_mode": p.protocol_mode.as_str(),
        "ignore_chatter": p.ignore_chatter,
        "hide_empty": p.hide_empty,
        "sensitive": p.sensitive,
        "speaker_primary": p.speaker_primary,
        "prompt_version": p.prompt_version,
    })
}

pub fn presets_json() -> Value {
    let list: Vec<Value> = all_presets().iter().map(preset_json).collect();
    json!({
        "catalog_version": mr_summarize::preset::CATALOG_VERSION,
        "presets": list,
    })
}

pub fn upsert_template(body: &Value) -> Result<Value, ApiError> {
    let (preset, list) = super::templates::upsert(body)?;
    let presets: Vec<Value> = list.iter().map(preset_json).collect();
    Ok(json!({
        "preset": preset_json(&preset),
        "presets": presets,
    }))
}

pub fn delete_template(id: &str) -> Result<Value, ApiError> {
    let id = id.trim();
    let list = super::templates::delete(id)?;
    if super::config::load().default_preset.as_deref() == Some(id) {
        if let Err(err) = update_settings(&json!({ "default_preset": Value::Null })) {
            crate::note!(
                "summary: не удалось сбросить default_preset после удаления шаблона: {}",
                err.code
            );
        }
    }
    let presets: Vec<Value> = list.iter().map(preset_json).collect();
    Ok(json!({ "presets": presets }))
}

pub fn settings_view() -> Value {
    let settings = config::load();
    let pj = presets_json();
    let gpu = super::gpu::status_json();
    json!({
        "settings": settings.public_json(),
        "presets": pj["presets"],
        "model": model_status_json(),
        "models": summary_models_status_json(),
        "reranker": reranker_status_json(),
        "capabilities": capabilities(),
        "gpu": gpu,
        "quality_supported": config::quality_profile_supported(),
    })
}

pub fn update_settings(body: &Value) -> Result<Value, ApiError> {
    let effective = config::load();
    let mut settings = config::stored();
    let mut profile_changed = false;
    if let Some(auto) = body.get("auto_suggest").and_then(Value::as_bool) {
        if effective.classifier == ClassifierMode::ManualOnly && auto {
            return Err(ApiError::new(
                409,
                "classifier_manual_only",
                "Рекомендация отключена: недостаточно проверенных данных.",
            ));
        }
        settings.auto_suggest = auto;
    }
    if let Some(preset) = body.get("default_preset") {
        settings.default_preset = match preset.as_str() {
            Some(id) if !id.is_empty() => {
                resolve_preset(id)
                    .ok_or_else(|| ApiError::new(400, "invalid_preset", "Неизвестный шаблон."))?;
                Some(id.to_string())
            }
            _ => None,
        };
    }
    if let Some(detail) = body.get("detail").and_then(Value::as_str) {
        settings.detail = Detail::parse(detail)
            .map_err(|_| ApiError::new(400, "invalid_detail", "Неизвестная подробность."))?;
    }
    if let Some(gpu) = body.get("gpu").and_then(Value::as_str) {
        settings.gpu = GpuMode::parse(gpu)
            .ok_or_else(|| ApiError::new(400, "invalid_gpu_mode", "Неизвестный режим GPU."))?;
    }
    if let Some(profile_raw) = body.get("profile").and_then(Value::as_str) {
        let parsed = SummaryProfile::parse(profile_raw)
            .ok_or_else(|| ApiError::new(400, "invalid_profile", "Неизвестный профиль модели."))?;
        if parsed != settings.profile {
            settings.profile = parsed;
            profile_changed = true;
        }
    }
    // Слот держим до конца записи настроек: иначе Q&A или итоги стартуют между
    // проверкой и kill_current и падают с backend_crashed.
    let profile_slot = profile_changed.then(|| {
        super::GENERATOR_SLOT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    });
    if profile_changed && super::qa::is_active() {
        return Err(ApiError::new(
            409,
            "busy_qa",
            "Формируется ответ на вопрос. Дождитесь окончания.",
        ));
    }
    if profile_changed && super::job::is_active() {
        return Err(ApiError::new(
            409,
            "summary_busy",
            "Собираются итоги. Дождитесь окончания.",
        ));
    }
    config::save(&settings).map_err(|_| {
        ApiError::new(
            500,
            "internal",
            "Внутренняя ошибка итогов. Повторите и проверьте лог.",
        )
    })?;
    if profile_changed {
        super::sidecar::kill_current();
        super::invalidate_model_cache();
    }
    drop(profile_slot);
    Ok(json!({ "settings": config::load().public_json() }))
}

#[cfg(test)]
#[path = "catalog_tests.rs"]
mod tests;
