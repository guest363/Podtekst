use std::sync::{Arc, Mutex};

use serde_json::json;

use super::files::{
    handle_attach_video, handle_extract_audio, handle_recording_delete, handle_recording_rename,
    handle_upload,
};
use super::media;
use super::media::{header_value, recordings_list, serve_media_snippet};
use super::{
    active_recording_path, drain_small_body, json_response, query_param, read_body_to_json,
    recording_blocked,
};
use crate::config::{
    configured_auto_detect_mode, configured_record_mode, record_mode_explicit,
    save_auto_detect_mode, save_record_mode, AutoDetectMode,
};
use crate::recording::{start_recording, stop_recording, RecordingState};

pub(super) fn dispatch(
    mut request: tiny_http::Request,
    method: &tiny_http::Method,
    path: &str,
    query: &str,
    state: &Arc<Mutex<RecordingState>>,
) {
    match (method, path) {
        (tiny_http::Method::Get, "/api/recordings") => {
            json_response(request, json!({"recordings": recordings_list()}), 200);
        }
        (tiny_http::Method::Get, "/api/recordings/search") => {
            let q = query_param(query, "q").unwrap_or_default();
            json_response(
                request,
                json!({"matches": media::search_recordings(&q)}),
                200,
            );
        }
        (tiny_http::Method::Post, "/api/recordings/rename") => {
            let body = read_body_to_json(&mut request);
            let path = body.get("path").and_then(|x| x.as_str()).unwrap_or("");
            let blocked = recording_blocked(state, path);
            handle_recording_rename(request, body, blocked);
        }
        (tiny_http::Method::Post, "/api/recordings/delete") => {
            let body = read_body_to_json(&mut request);
            let path = body.get("path").and_then(|x| x.as_str()).unwrap_or("");
            let blocked = recording_blocked(state, path);
            handle_recording_delete(request, body, blocked);
        }
        (tiny_http::Method::Get, "/api/record/mode") => {
            json_response(
                request,
                json!({
                    "ok": true,
                    "mode": configured_record_mode(),
                    "explicit": record_mode_explicit(),
                }),
                200,
            );
        }
        (tiny_http::Method::Post, "/api/record/mode") => {
            let body = read_body_to_json(&mut request);
            match body.get("mode").and_then(|x| x.as_str()) {
                Some(m @ ("split" | "mix")) => {
                    save_record_mode(m);
                    json_response(request, json!({"ok": true, "mode": m}), 200);
                }
                _ => json_response(
                    request,
                    json!({"ok": false, "error": "Режим: split или mix"}),
                    400,
                ),
            }
        }
        (tiny_http::Method::Get, "/api/record/auto_detect") => {
            let cap = mr_audio::capture::detection_capability();
            json_response(
                request,
                json!({
                    "ok": true,
                    "mode": configured_auto_detect_mode().as_str(),
                    "supported": cap != mr_audio::capture::DetectionCapability::Unsupported,
                    "capability": crate::auto_detect::capability_str(cap),
                }),
                200,
            );
        }
        (tiny_http::Method::Post, "/api/record/auto_detect") => {
            let body = read_body_to_json(&mut request);
            match body
                .get("mode")
                .and_then(|x| x.as_str())
                .and_then(AutoDetectMode::parse)
            {
                Some(mode) => {
                    save_auto_detect_mode(mode);
                    crate::auto_detect::notify_mode_changed();
                    json_response(request, json!({"ok": true, "mode": mode.as_str()}), 200);
                }
                None => json_response(
                    request,
                    json!({"ok": false, "error": "Режим: off, notify или auto"}),
                    400,
                ),
            }
        }
        (tiny_http::Method::Post, "/api/record/auto_detect/dismiss") => {
            drain_small_body(&mut request);
            crate::auto_detect::dismiss_prompt();
            json_response(request, json!({"ok": true}), 200);
        }
        (tiny_http::Method::Post, "/api/media/extract_audio") => {
            let body = read_body_to_json(&mut request);
            handle_extract_audio(request, body);
        }
        (tiny_http::Method::Get, "/api/media/snippet") => {
            serve_media_snippet(request, query);
        }
        (tiny_http::Method::Post, "/api/upload") => {
            handle_upload(request);
        }
        (tiny_http::Method::Post, "/api/record/start") => {
            let body = read_body_to_json(&mut request);
            let mode = body.get("mode").and_then(|m| m.as_str()).unwrap_or("split");
            let screen = body
                .get("screen")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !matches!(mode, "split" | "mix") {
                json_response(
                    request,
                    json!({"ok": false, "error": "Режим записи должен быть split или mix"}),
                    400,
                );
            } else {
                let res = start_recording(state, mode, screen);
                json_response(request, res, 200);
            }
        }
        (tiny_http::Method::Post, "/api/record/stop") => {
            let body = read_body_to_json(&mut request);
            let defer = body
                .get("defer_autotranscribe")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let res = stop_recording(state, defer);
            json_response(request, res, 200);
        }
        (tiny_http::Method::Post, "/api/recording/attach_video") => {
            let audio = header_value(&request, "X-Audio-Path").unwrap_or_default();
            let blocked = active_recording_path(state, &audio);
            handle_attach_video(request, blocked);
        }
        _ => {
            let resp = tiny_http::Response::from_string("Not Found").with_status_code(404);
            let _ = request.respond(resp);
        }
    }
}
