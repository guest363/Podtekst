use serde_json::json;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Instant;

use crate::config::save_dir;

use super::checkpoint::WavCheckpoint;
use super::state::{
    notify_recording_state, publish_lifecycle_path, publish_lifecycle_state, RecordingState,
};
use super::{new_session_id, now_secs, recording_name, unique_media_path};

pub(crate) fn start_recording_inner(
    st: &mut RecordingState,
    mode: &str,
    record_screen: bool,
) -> serde_json::Value {
    if let Err(early) = reject_second_start(st) {
        return early;
    }
    let plan = plan_start(mode);
    if let Some(early) = start_fake_capture(&plan, st) {
        return early;
    }
    let devices = build_capture_request(&plan);
    let session = match start_capture_session(&plan, &devices.request) {
        Ok(session) => session,
        Err(early) => return early,
    };
    let captured = match start_checkpoint_and_mode(&plan, &devices, session) {
        Ok(captured) => captured,
        Err(early) => return early,
    };
    let screen = start_screen_capture(record_screen, plan.started, captured.audio_started);
    publish_recording_started(st, plan, captured, screen, devices)
}

fn reject_second_start(st: &RecordingState) -> Result<(), serde_json::Value> {
    if st.is_recording {
        crate::journal::error(None, "start", "already_recording", "Запись уже идёт");
        return Err(json!({"ok": false, "error": "Запись уже идёт"}));
    }
    Ok(())
}

struct PlannedStart {
    session_id: String,
    catalog: mr_audio::capture::DeviceCatalog,
    mode: &'static str,
    dir: PathBuf,
    started: u64,
    out: PathBuf,
    fname: String,
}

fn plan_start(mode: &str) -> PlannedStart {
    // Запись выигрывает у итогов: отмена до создания сессии записи.
    crate::summary::cancel_for_recording();
    let session_id = new_session_id();
    let catalog = mr_audio::capture::devices();
    let has_system = catalog.default_system.is_some();
    // Платформы без второго канала (например, macOS без BlackHole) не могут
    // писать split: он дал бы канал из нулей и зря удвоил файл и VAD.
    let mode = if mode == "mix" || !has_system {
        "mix"
    } else {
        "split"
    };
    let dir = save_dir();
    let _ = std::fs::create_dir_all(&dir);
    let started = now_secs();
    let fname = recording_name(started, None);
    let out = unique_media_path(&dir, &fname);
    let fname = out
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or(fname);
    crate::media_registry::mark_owned(&out);
    publish_lifecycle_path(&out, started, mode);
    PlannedStart {
        session_id,
        catalog,
        mode,
        dir,
        started,
        out,
        fname,
    }
}

fn start_fake_capture(plan: &PlannedStart, st: &mut RecordingState) -> Option<serde_json::Value> {
    // Тесты и машины без аудио: явный фейк вместо молчаливой тишины.
    if std::env::var("MR_FAKE_CAPTURE").is_ok() {
        let _ = mr_audio::write_stereo_wav(&plan.out, &vec![0.0; 16000], &vec![0.0; 16000], 16000);
        st.is_recording = true;
        notify_recording_state(true);
        st.start_time = now_secs();
        st.current_file = Some(plan.out.to_string_lossy().to_string());
        st.mode = plan.mode.to_string();
        st.warnings.clear();
        st.session_id = Some(plan.session_id.clone());
        crate::journal::start(&plan.session_id, plan.mode, "Тестовый захват", None, false);
        publish_lifecycle_state(st);
        return Some(
            json!({"ok": true, "file": plan.out.to_string_lossy(), "filename": plan.fname}),
        );
    }
    None
}

struct DeviceChoice {
    request: mr_audio::capture::CaptureRequest,
    mic_label: String,
    muted: bool,
    stem: String,
}

fn build_capture_request(plan: &PlannedStart) -> DeviceChoice {
    let PlannedStart {
        catalog, dir, out, ..
    } = plan;
    let mic_id = catalog.default_input.clone();
    let mic_dev = catalog
        .inputs
        .iter()
        .find(|d| Some(&d.id) == mic_id.as_ref())
        .or_else(|| catalog.inputs.first());
    let mic_label = mic_dev
        .map(|d| d.name.clone())
        .unwrap_or_else(|| "Микрофон".to_string());
    let muted = mic_dev.map(|d| d.muted).unwrap_or(false);
    let system_id = catalog.default_system.clone();

    let stem = out
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "take".to_string());
    let mic_raw = dir.join(format!(".{stem}.mic.f32"));
    let sys_raw = dir.join(format!(".{stem}.sys.f32"));
    let _ = std::fs::remove_file(&mic_raw);
    let _ = std::fs::remove_file(&sys_raw);
    let request = mr_audio::capture::CaptureRequest {
        rate: 16000,
        mic: mic_id,
        system: system_id,
        mic_path: mic_raw,
        system_path: sys_raw,
    };
    DeviceChoice {
        request,
        mic_label,
        muted,
        stem,
    }
}

fn start_capture_session(
    plan: &PlannedStart,
    request: &mr_audio::capture::CaptureRequest,
) -> Result<mr_audio::capture::CaptureSession, serde_json::Value> {
    match mr_audio::capture::start_capture(request) {
        Ok(session) => Ok(session),
        Err(e) => {
            crate::media_registry::unmark_owned(&plan.out);
            let message = e.to_string();
            crate::journal::error(
                Some(&plan.session_id),
                "capture",
                "capture_failed",
                &message,
            );
            Err(json!({"ok": false, "error": message}))
        }
    }
}

struct CapturedStart {
    checkpoint: std::sync::Arc<WavCheckpoint>,
    session: mr_audio::capture::CaptureSession,
    has_sys: bool,
    sys_error: Option<String>,
    actual_mode: &'static str,
    audio_started: Instant,
}

fn start_checkpoint_and_mode(
    plan: &PlannedStart,
    devices: &DeviceChoice,
    session: mr_audio::capture::CaptureSession,
) -> Result<CapturedStart, serde_json::Value> {
    // Аудио уже пишется: от этой точки считаем, насколько отстал старт видео.
    let audio_started = Instant::now();
    let has_sys = session.system.is_some();
    let sys_error = session.system_error.clone();
    // Если системный канал не открылся, честно пишем моно, а не стерео с нулями.
    let actual_mode = if has_sys { plan.mode } else { "mix" };
    let dir = &plan.dir;
    let stem = &devices.stem;
    let _ = std::fs::write(dir.join(format!(".{stem}.mode")), actual_mode);
    let checkpoint = match WavCheckpoint::start(
        &plan.out,
        devices.request.mic_path.clone(),
        has_sys.then(|| devices.request.system_path.clone()),
        actual_mode == "mix",
    ) {
        Ok(checkpoint) => checkpoint,
        Err(e) => {
            let mut session = session;
            session.stop();
            crate::media_registry::unmark_owned(&plan.out);
            crate::journal::error(
                Some(&plan.session_id),
                "checkpoint",
                "checkpoint_failed",
                &e,
            );
            return Err(json!({"ok": false, "error": e}));
        }
    };
    Ok(CapturedStart {
        checkpoint,
        session,
        has_sys,
        sys_error,
        actual_mode,
        audio_started,
    })
}

struct ScreenStart {
    screen_session: Option<std::sync::Arc<Mutex<Option<crate::screen::ScreenCaptureSession>>>>,
    screen_error: Option<String>,
}

fn start_screen_capture(record_screen: bool, started: u64, audio_started: Instant) -> ScreenStart {
    let mut screen_error = None;
    let screen_session = if record_screen {
        match crate::screen::ScreenCaptureSession::start(started, audio_started) {
            Ok(sess) => Some(std::sync::Arc::new(Mutex::new(Some(sess)))),
            Err(e) => {
                // Сбой захвата экрана не должен отнимать запись звука встречи.
                crate::note!("[SCREEN] Запись экрана не запустилась, пишу только звук: {e}");
                screen_error = Some(format!("Ошибка запуска записи экрана: {e}"));
                None
            }
        }
    } else {
        None
    };
    ScreenStart {
        screen_session,
        screen_error,
    }
}

fn publish_recording_started(
    st: &mut RecordingState,
    plan: PlannedStart,
    captured: CapturedStart,
    screen: ScreenStart,
    devices: DeviceChoice,
) -> serde_json::Value {
    let PlannedStart {
        session_id,
        catalog,
        started,
        out,
        fname,
        ..
    } = plan;
    let CapturedStart {
        checkpoint,
        session,
        has_sys,
        sys_error,
        actual_mode,
        ..
    } = captured;
    let ScreenStart {
        screen_session,
        screen_error,
    } = screen;
    let DeviceChoice {
        mic_label, muted, ..
    } = devices;
    st.capture = Some(std::sync::Arc::new(Mutex::new(session)));
    st.checkpoint = Some(checkpoint);
    st.screen_session = screen_session;
    st.is_recording = true;
    notify_recording_state(true);
    st.start_time = started;
    st.current_file = Some(out.to_string_lossy().to_string());
    st.mode = actual_mode.to_string();
    st.session_id = Some(session_id.clone());
    st.warnings.clear();
    if let Some(e) = sys_error.as_ref() {
        st.warnings.push(format!("system: {e}"));
    }
    if let Some(e) = screen_error.as_ref() {
        st.warnings.push(format!("screen: {e}"));
    }
    let sys_label = if has_sys {
        catalog
            .system
            .iter()
            .find(|d| catalog.default_system.as_deref() == Some(d.id.as_str()))
            .map(|d| d.name.clone())
    } else {
        None
    };
    let screen_started = st.screen_session.is_some();
    crate::journal::start(
        &session_id,
        actual_mode,
        &mic_label,
        sys_label.as_deref(),
        screen_started,
    );
    publish_lifecycle_state(st);
    json!({"ok": true, "file": out.to_string_lossy(), "filename": fname,
        "mic": mic_label, "mic_muted": muted,
        "sys": has_sys, "sys_error": sys_error,
        "screen_error": screen_error})
}
