use std::sync::{Arc, Mutex};

use mr_audio::get_audio_devices_info;
use serde_json::json;

use super::update;
use super::{json_response, query_param, read_body_to_json};
use crate::config::{app_data_dir, save_dir};
use crate::recording::{now_secs, RecordingState};

const DONATE_TIPS_URL: &str = "https://tips.tips/000490393";

fn donation_methods() -> serde_json::Value {
    if DONATE_TIPS_URL.is_empty() {
        return json!([]);
    }
    json!([{
        "title": "Чаевые автору",
        "desc": "СБП или банковская карта",
        "url": DONATE_TIPS_URL
    }])
}

pub(super) fn dispatch(
    mut request: tiny_http::Request,
    method: &tiny_http::Method,
    path: &str,
    query: &str,
    state: &Arc<Mutex<RecordingState>>,
) {
    match (method, path) {
        (tiny_http::Method::Get, "/api/status") => {
            let st = crate::recording::effective_state(state);
            let elapsed = if st.is_recording {
                now_secs().saturating_sub(st.start_time)
            } else {
                0
            };
            let dev = get_audio_devices_info();
            let levels = st
                .capture
                .as_ref()
                .and_then(|c| c.lock().ok())
                .map(|s| (s.mic_level(), s.system_level()))
                .unwrap_or((0.0, 0.0));
            let mic_level = levels.0;
            let sys_level = levels.1;
            #[cfg(feature = "onnx")]
            let transcribing = crate::transcribe::is_transcribe_running();
            #[cfg(feature = "onnx")]
            let transcribing_file = crate::transcribe::transcribing_file();
            #[cfg(not(feature = "onnx"))]
            let transcribing = false;
            #[cfg(not(feature = "onnx"))]
            let transcribing_file = String::new();
            let mut status = json!({
                "recording": st.is_recording,
                "version": env!("CARGO_PKG_VERSION"),
                "arch": std::env::consts::ARCH,
                "self_update": update::available_for_status(),
                "transcribing": transcribing,
                "transcribing_file": transcribing_file,
                "elapsed": elapsed,
                "current_file": st.current_file,
                "mode": st.mode,
                "device": dev,
                "platform": std::env::consts::OS,
                "recordings_dir": save_dir().to_string_lossy(),
                "mic_level": mic_level,
                "sys_level": sys_level,
                "screen_recording": st.screen_session.is_some(),
                "screen_supported": crate::screen::is_screen_capture_supported(),
                "system_audio_permission": mr_audio::capture::system_audio_permission(),
                "ffmpeg": crate::ffmpeg_dl::status_json(),
                "core": "rust",
            });
            status["features"] = json!({"summary": crate::summary::supported()});
            status["auto_detect"] = crate::auto_detect::status_snapshot();
            if let (Some(target), Some(extra)) = (
                status.as_object_mut(),
                crate::summary::status_fields().as_object(),
            ) {
                for (key, value) in extra {
                    target.insert(key.clone(), value.clone());
                }
            }
            json_response(request, status, 200);
        }
        (tiny_http::Method::Post, "/api/tools/ffmpeg/download") => {
            let query_force = query_param(query, "force").as_deref() == Some("1");
            let body = read_body_to_json(&mut request);
            let force = query_force || body.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
            match crate::ffmpeg_dl::start_download(force) {
                Ok(()) => json_response(request, json!({"ok": true}), 200),
                Err(e) => json_response(request, json!({"ok": false, "error": e}), 409),
            }
        }
        (tiny_http::Method::Get, "/api/support/info") => {
            let cfg_path = app_data_dir().join("config.json");
            let cfg: serde_json::Value = std::fs::read_to_string(&cfg_path)
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or(json!({}));
            json_response(
                request,
                json!({
                    "ok": true,
                    "donation": {"title": "Поддержать развитие Open Source проекта", "methods": donation_methods()},
                    "stats": {
                        "transcribed_count": cfg.get("transcribed_count").and_then(|v| v.as_u64()).unwrap_or(0),
                        "total_saved_minutes": cfg.get("total_saved_minutes").and_then(|v| v.as_f64()).unwrap_or(0.0),
                        "donate_prompt_dismissed": cfg.get("donate_prompt_dismissed").and_then(|v| v.as_bool()).unwrap_or(false),
                    },
                }),
                200,
            );
        }
        (tiny_http::Method::Post, "/api/support/dismiss") => {
            crate::config::update_config(|cfg| {
                cfg["donate_prompt_dismissed"] = json!(true);
            });
            json_response(request, json!({"ok": true}), 200);
        }
        _ => {
            let resp = tiny_http::Response::from_string("Not Found").with_status_code(404);
            let _ = request.respond(resp);
        }
    }
}
