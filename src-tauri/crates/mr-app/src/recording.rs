mod checkpoint;
mod finalize;
mod recover;
#[cfg(unix)]
pub(crate) mod shutdown;
mod start;
mod state;
mod stop;

use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use state::{lifecycle, RECORDING_AUTO};

pub(crate) use recover::recover_interrupted;
pub(crate) use start::start_recording_inner;
#[cfg(feature = "tauri-ui")]
pub(crate) use state::set_recording_state_callback;
pub(crate) use state::{
    clear_auto_started, effective_state, is_active, is_auto_recording, is_lifecycle_in_flight,
    RecordingState,
};
pub(crate) use stop::stop_recording_inner;

pub(crate) fn start_recording(
    state: &Arc<Mutex<RecordingState>>,
    mode: &str,
    screen: bool,
) -> serde_json::Value {
    lifecycle(state, |st| {
        let res = start_recording_inner(st, mode, screen);
        if res.get("ok").and_then(|x| x.as_bool()) == Some(true) {
            RECORDING_AUTO.store(false, Ordering::SeqCst);
            crate::auto_detect::on_manual_start();
        }
        res
    })
}

pub(crate) fn stop_recording(
    state: &Arc<Mutex<RecordingState>>,
    defer_autotranscribe: bool,
) -> serde_json::Value {
    lifecycle(state, |st| {
        let was_recording = st.is_recording;
        let res = stop_recording_inner(st, defer_autotranscribe);
        if was_recording && !st.is_recording {
            crate::auto_detect::on_manual_stop();
        }
        res
    })
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn new_session_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{millis:x}-{:x}", std::process::id())
}

/// Разделитель часов и минут: двоеточие нельзя в имени файла на Windows.
fn clock_sep() -> char {
    if cfg!(windows) {
        '-'
    } else {
        ':'
    }
}

fn local_clock(secs: u64) -> String {
    let dt = chrono::DateTime::from_timestamp(secs as i64, 0)
        .map(|d| d.with_timezone(&chrono::Local))
        .unwrap_or_else(chrono::Local::now);
    format!("{}{}{}", dt.format("%H"), clock_sep(), dt.format("%M"))
}

fn local_date(secs: u64) -> String {
    let dt = chrono::DateTime::from_timestamp(secs as i64, 0)
        .map(|d| d.with_timezone(&chrono::Local))
        .unwrap_or_else(chrono::Local::now);
    dt.format("%d-%m-%Y").to_string()
}

pub(crate) fn recording_name(start: u64, end: Option<u64>) -> String {
    let date = local_date(start);
    match end {
        Some(e) => format!("{}-{}__{}.wav", local_clock(start), local_clock(e), date),
        None => format!("{}__{}.wav", local_clock(start), date),
    }
}

/// Свободный путь: не перезаписываем существующую запись при совпадении имени.
pub(crate) fn unique_media_path(dir: &Path, fname: &str) -> PathBuf {
    // symlink_metadata, а не exists: висячий симлинк exists() считает свободным,
    // а rename_no_replace потом вечно получает AlreadyExists на том же имени.
    let free = |path: &Path| path.symlink_metadata().is_err();
    let first = dir.join(fname);
    if free(&first) {
        return first;
    }
    let p = Path::new(fname);
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| fname.to_string());
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for i in 2..1000 {
        let cand = dir.join(format!("{stem} ({i}){ext}"));
        if free(&cand) {
            return cand;
        }
    }
    static FALLBACK_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    loop {
        let seq = FALLBACK_SEQ.fetch_add(1, Ordering::Relaxed);
        let cand = dir.join(format!("{stem} ({nanos}-{seq}){ext}"));
        if free(&cand) {
            return cand;
        }
    }
}

pub(crate) fn maybe_autotranscribe(file: &str) {
    #[cfg(all(feature = "onnx", not(test)))]
    {
        if !crate::config::configured_auto_transcribe() || !Path::new(file).is_file() {
            return;
        }
        let manifest = mr_models::load_bundled_manifest();
        let models = mr_models::get_models_status(&crate::config::app_data_dir(), &manifest);
        let has_vad = models
            .iter()
            .any(|m| m.id == "vad-silero-v6" && m.is_installed);
        let has_asr = models.iter().any(|m| {
            let id = m.id.to_ascii_lowercase();
            m.is_installed
                && !id.contains("ctc")
                && (id.contains("gigaam") || id.contains("whisper"))
        });
        if !has_vad || !has_asr {
            log::info!(target: "transcribe", has_vad, has_asr; "ev=autotranscribe.skip_missing_models");
            return;
        }
        let opts = crate::transcribe::TranscribeOptions {
            speaker_left: "Я".to_string(),
            speaker_right: "Собеседник".to_string(),
            engine: "auto".to_string(),
            language: "auto".to_string(),
            min_speakers: 0,
            max_speakers: 0,
            hotwords: crate::config::effective_hotwords(),
            ctc_enabled: crate::config::configured_ctc_enabled(),
        };
        let _ = crate::transcribe::spawn_transcription_worker(PathBuf::from(file), opts);
    }
    #[cfg(not(all(feature = "onnx", not(test))))]
    let _ = file;
}

fn start_recording_notified(st: &mut RecordingState, auto: bool) -> serde_json::Value {
    let mode = crate::configured_record_mode();
    let res = start_recording_inner(st, &mode, false);
    if res.get("ok").and_then(|x| x.as_bool()) == Some(true) {
        let effective_auto = auto
            && crate::config::configured_auto_detect_mode() == crate::config::AutoDetectMode::Auto;
        RECORDING_AUTO.store(effective_auto, Ordering::SeqCst);
        if !effective_auto {
            crate::auto_detect::on_manual_start();
        }
        let sys = res.get("sys").and_then(|x| x.as_bool()).unwrap_or(false);
        let what = match (effective_auto, sys) {
            (true, true) => "Автозапись началась (микрофон + система)",
            (true, false) => "Автозапись началась (микрофон)",
            (false, true) => "🔴 Запись началась (микрофон + система)",
            (false, false) => "🔴 Запись началась (микрофон)",
        };
        crate::desktop::notify_icon("Подтекст", what, "media-record");
    } else if !auto {
        let err = res
            .get("error")
            .and_then(|x| x.as_str())
            .unwrap_or("Ошибка начала записи");
        crate::desktop::notify_icon("Подтекст", &format!("❌ {err}"), "dialog-error");
    }
    res
}

fn stop_recording_notified(st: &mut RecordingState, auto: bool) -> serde_json::Value {
    let was_recording = st.is_recording;
    let res = stop_recording_inner(st, false);
    if !auto && was_recording && !st.is_recording {
        crate::auto_detect::on_manual_stop();
    }
    if res.get("ok").and_then(|x| x.as_bool()) == Some(true) {
        let fname = res
            .get("filename")
            .and_then(|x| x.as_str())
            .unwrap_or("Запись сохранена");
        crate::desktop::notify_icon(
            "Подтекст",
            &format!("⏹ Запись сохранена:\n{fname}"),
            "document-save",
        );
    } else if !auto {
        let err = res
            .get("error")
            .and_then(|x| x.as_str())
            .unwrap_or("Ошибка остановки записи");
        crate::desktop::notify_icon("Подтекст", &format!("❌ {err}"), "dialog-error");
    }
    res
}

pub(crate) fn start_recording_with_notify(state: &Arc<Mutex<RecordingState>>) -> serde_json::Value {
    lifecycle(state, |st| start_recording_notified(st, false))
}

pub(crate) fn stop_recording_with_notify(state: &Arc<Mutex<RecordingState>>) -> serde_json::Value {
    lifecycle(state, |st| stop_recording_notified(st, false))
}

pub(crate) fn start_recording_auto(state: &Arc<Mutex<RecordingState>>) -> serde_json::Value {
    lifecycle(state, |st| {
        if st.is_recording
            || crate::config::configured_auto_detect_mode() != crate::config::AutoDetectMode::Auto
        {
            return json!({"ok": false, "aborted": true});
        }
        start_recording_notified(st, true)
    })
}

pub(crate) fn stop_recording_auto(state: &Arc<Mutex<RecordingState>>) -> serde_json::Value {
    lifecycle(state, |st| {
        if !st.is_recording || !is_auto_recording() {
            return json!({"ok": false, "error": "Автозапись не активна"});
        }
        stop_recording_notified(st, true)
    })
}

pub(crate) fn toggle_recording_with_notify(
    state: &Arc<Mutex<RecordingState>>,
) -> serde_json::Value {
    lifecycle(state, |st| {
        if st.is_recording {
            stop_recording_notified(st, false)
        } else {
            start_recording_notified(st, false)
        }
    })
}

#[cfg(test)]
fn raw_bytes(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

#[cfg(test)]
struct RecTempDir(PathBuf);

#[cfg(test)]
impl RecTempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("mr-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for RecTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
#[path = "recording_checkpoint_tests.rs"]
mod checkpoint_tests;

#[cfg(test)]
#[path = "recording_tests.rs"]
mod tests;
