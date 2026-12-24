use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use super::finalize::{
    finalize_recording_name, finalize_tracks, recover_after_finalize_failure, ScreenGuard,
};
use super::now_secs;
use super::state::{
    notify_recording_state, publish_lifecycle_state, RecordingState, RECORDING_AUTO,
};

pub(crate) fn stop_recording_inner(
    st: &mut RecordingState,
    defer_autotranscribe: bool,
) -> serde_json::Value {
    if !st.is_recording {
        crate::journal::error(
            st.session_id.as_deref(),
            "stop",
            "not_recording",
            "Запись не активна",
        );
        return json!({"ok": false, "error": "Запись не активна"});
    }
    let session = st.session_id.clone();
    st.is_recording = false;
    RECORDING_AUTO.store(false, Ordering::SeqCst);
    notify_recording_state(false);
    let ended = now_secs();
    let started = st.start_time;
    let elapsed = ended.saturating_sub(started);
    let file = st.current_file.clone().unwrap_or_default();
    let out_path = PathBuf::from(&file);
    if let Some(checkpoint) = st.checkpoint.take() {
        checkpoint.stop();
    }
    // Экран снимаем до финализации: при любой ошибке ниже сессия должна быть
    // остановлена, иначе ffmpeg продолжает писать экран после сбоя (P7).
    let mut screen = ScreenGuard(st.screen_session.take());
    let mode = st.mode.clone();
    let mut peak: Option<f32> = None;
    let mut sys_peak: Option<f32> = None;
    let mut mic_missing = false;
    if let Some(capture) = st.capture.take() {
        let mut sys_none: Option<bool> = None;
        let finalize_res =
            (|| -> std::result::Result<(f32, Vec<String>, bool, Option<f32>), String> {
                let (mic_path, sys_path, session_peak, capture_lost) = {
                    let mut session = capture.lock().map_err(|_| "захват занят".to_string())?;
                    let mic = session.mic.as_ref().map(|s| s.path.clone());
                    let sys = session.system.as_ref().map(|s| s.path.clone());
                    let peak = session.mic_peak();
                    let mut lost = Vec::new();
                    for (stream, label) in
                        [(&session.mic, "микрофон"), (&session.system, "система")]
                    {
                        if stream.as_ref().is_some_and(|s| s.has_finished()) {
                            lost.push(format!("{label}: захват звука прервался"));
                        }
                    }
                    session.stop();
                    (mic, sys, peak, lost)
                };
                st.warnings.extend(capture_lost);
                sys_none = Some(sys_path.is_none());
                finalize_tracks(
                    mic_path.as_deref(),
                    sys_path.as_deref(),
                    session_peak,
                    &out_path,
                    &mode,
                )
            })();
        match finalize_res {
            Ok((p, warnings, missing, sp)) => {
                peak = Some(p);
                mic_missing = missing;
                sys_peak = sp;
                st.warnings.extend(warnings);
            }
            Err(e) => match recover_after_finalize_failure(&out_path, &mode, sys_none, &e) {
                Ok(warning) => {
                    st.warnings.push(warning);
                }
                Err((msg, remove_owned)) => {
                    if remove_owned {
                        crate::media_registry::unmark_owned(&out_path);
                    }
                    st.current_file = None;
                    crate::journal::error(session.as_deref(), "finalize", "finalize_failed", &msg);
                    st.session_id = None;
                    return json!({"ok": false, "error": msg});
                }
            },
        }
    }
    let old_path = PathBuf::from(&file);
    let (mut file, mut name) = finalize_recording_name(&file, started, ended);
    if old_path != Path::new(&file) {
        crate::media_registry::path_renamed(&old_path, Path::new(&file));
    }

    let mut is_video = false;
    if let Some(session) = screen.take() {
        let video_offset = session.offset_sec();
        match session.stop() {
            Ok(video_tmp) => {
                let final_video = Path::new(&file).with_extension("mp4");
                match crate::screen::mux_screen_and_audio(
                    &video_tmp,
                    Path::new(&file),
                    &final_video,
                    video_offset,
                ) {
                    Ok(()) => {
                        crate::media_registry::unmark_owned(Path::new(&file));
                        crate::media_registry::mark_owned(&final_video);
                        file = final_video.to_string_lossy().to_string();
                        name = final_video
                            .file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or(name);
                        is_video = true;
                    }
                    Err(e) => {
                        crate::note!("[SCREEN] Ошибка склейки видео с аудио: {e}");
                        st.warnings.push(format!("screen mux: {e}"));
                    }
                }
            }
            Err(e) => {
                crate::note!("[SCREEN] Ошибка остановки захвата экрана: {e}");
                st.warnings.push(format!("screen stop: {e}"));
            }
        }
    }

    st.current_file = Some(file.clone());
    let mut resp = json!({
        "ok": true,
        "file": file,
        "filename": name,
        "elapsed_sec": elapsed,
        "is_video": is_video,
        "mic_missing": mic_missing,
    });
    if let Some(p) = peak {
        // shortcut: порог −46 дБFS; тише — почти наверняка мьют/не тот источник, чинить выбором дефолта в pactl
        resp["silent"] = json!(p < 0.005);
        resp["peak"] = json!(p);
    }
    if let Some(p) = sys_peak {
        resp["sys_silent"] = json!(p < 0.001);
        resp["sys_peak"] = json!(p);
    }
    crate::journal::finish(
        session.as_deref().unwrap_or_default(),
        "ok",
        elapsed as f64,
        &st.mode,
        if st.mode == "mix" { 1 } else { 2 },
        Path::new(&file),
        Path::new(&file).is_file(),
        is_video,
        resp.get("silent")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        resp.get("sys_silent")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        &st.warnings,
    );
    st.session_id = None;
    publish_lifecycle_state(st);
    if !defer_autotranscribe {
        super::maybe_autotranscribe(&file);
    }
    resp
}
