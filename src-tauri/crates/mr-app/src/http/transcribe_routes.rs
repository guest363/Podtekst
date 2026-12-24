use std::sync::{Arc, Mutex};

use serde_json::json;

use super::export_dialog::handle_save_dialog;
use super::transcribe_api::{
    handle_hotwords_save, handle_models_cancel, handle_models_remove, handle_models_update,
    handle_transcribe_start, serve_hotwords, serve_transcribe_stream, serve_transcript,
};
#[cfg(feature = "onnx")]
use super::transcribe_api::{handle_queue_clear, handle_queue_get, handle_queue_remove};
#[cfg(feature = "onnx")]
use super::transcript_edit::handle_transcript_edit;
use super::{json_response, read_body_to_json};
use crate::config::{app_data_dir, configured_auto_transcribe, save_auto_transcribe};
use crate::recording::RecordingState;

#[cfg(not(feature = "onnx"))]
fn handle_transcript_edit(request: tiny_http::Request, _body: serde_json::Value) {
    json_response(
        request,
        json!({"ok": false, "error": "Правка расшифровки недоступна: сборка без onnx"}),
        501,
    );
}

pub(super) fn dispatch(
    mut request: tiny_http::Request,
    method: &tiny_http::Method,
    path: &str,
    query: &str,
    state: &Arc<Mutex<RecordingState>>,
) {
    match (method, path) {
        (tiny_http::Method::Get, "/api/transcribe/auto") => {
            json_response(
                request,
                json!({"ok": true, "enabled": configured_auto_transcribe()}),
                200,
            );
        }
        (tiny_http::Method::Post, "/api/transcribe/auto") => {
            let body = read_body_to_json(&mut request);
            match body.get("enabled").and_then(|x| x.as_bool()) {
                Some(enabled) => {
                    save_auto_transcribe(enabled);
                    json_response(request, json!({"ok": true, "enabled": enabled}), 200);
                }
                None => json_response(
                    request,
                    json!({"ok": false, "error": "Нужно поле enabled"}),
                    400,
                ),
            }
        }
        (tiny_http::Method::Get, "/api/models") => {
            let app = app_data_dir();
            let manifest = mr_models::load_bundled_manifest();
            let status = mr_models::get_models_status(&app, &manifest);
            json_response(
                request,
                json!({
                    "ok": true,
                    "models": status,
                    "manifest_updated_at": mr_models::manifest_updated_at(),
                }),
                200,
            );
        }
        (tiny_http::Method::Get, "/api/hotwords") => {
            serve_hotwords(request);
        }
        (tiny_http::Method::Post, "/api/hotwords") => {
            let body = read_body_to_json(&mut request);
            handle_hotwords_save(request, body);
        }
        (tiny_http::Method::Get, "/api/transcript") => {
            serve_transcript(request, query);
        }
        (tiny_http::Method::Post, "/api/transcript/edit") => {
            let body = read_body_to_json(&mut request);
            handle_transcript_edit(request, body);
        }
        (tiny_http::Method::Post, "/api/export/save_dialog") => {
            handle_save_dialog(request, query);
        }
        #[cfg(feature = "onnx")]
        (tiny_http::Method::Get, "/api/transcribe/queue") => {
            handle_queue_get(request);
        }
        #[cfg(feature = "onnx")]
        (tiny_http::Method::Post, "/api/transcribe/queue/remove") => {
            let body = read_body_to_json(&mut request);
            handle_queue_remove(request, body);
        }
        #[cfg(feature = "onnx")]
        (tiny_http::Method::Post, "/api/transcribe/queue/clear") => {
            handle_queue_clear(request);
        }
        (tiny_http::Method::Get, "/api/transcribe_stream") => {
            serve_transcribe_stream(request);
        }
        (tiny_http::Method::Post, "/api/transcribe/start") => {
            let recording = crate::recording::effective_state(state).is_recording
                || crate::recording::is_lifecycle_in_flight();
            if recording {
                json_response(
                    request,
                    json!({"ok": false, "error": "Сначала остановите запись"}),
                    409,
                );
            } else {
                let body = read_body_to_json(&mut request);
                handle_transcribe_start(request, body);
            }
        }
        (tiny_http::Method::Post, "/api/models/update") => {
            let body = read_body_to_json(&mut request);
            let (recording, screen) = {
                let st = crate::recording::effective_state(state);
                (
                    st.is_recording || crate::recording::is_lifecycle_in_flight(),
                    st.screen_session.is_some(),
                )
            };
            if recording || screen {
                let message = if recording {
                    "Идёт запись. Остановите запись и повторите."
                } else {
                    "Идёт запись экрана. Остановите запись и повторите."
                };
                json_response(
                    request,
                    json!({
                        "ok": false,
                        "error": message,
                        "error_code": if recording { "busy_recording" } else { "busy_screen" },
                        "retryable": true,
                    }),
                    409,
                );
            } else {
                handle_models_update(request, body);
            }
        }
        (tiny_http::Method::Post, "/api/models/cancel") => {
            let body = read_body_to_json(&mut request);
            handle_models_cancel(request, body);
        }
        (tiny_http::Method::Post, "/api/models/remove") => {
            let body = read_body_to_json(&mut request);
            let (recording, screen) = {
                let st = crate::recording::effective_state(state);
                (
                    st.is_recording || crate::recording::is_lifecycle_in_flight(),
                    st.screen_session.is_some(),
                )
            };
            if recording || screen {
                json_response(
                    request,
                    json!({"ok": false, "error": "Остановите запись перед удалением модели.", "error_code": "busy_recording"}),
                    409,
                );
            } else {
                handle_models_remove(request, body);
            }
        }
        _ => {
            let resp = tiny_http::Response::from_string("Not Found").with_status_code(404);
            let _ = request.respond(resp);
        }
    }
}
