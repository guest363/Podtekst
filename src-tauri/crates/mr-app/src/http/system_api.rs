use serde_json::json;
use std::io::Read;

use super::json_response;
use std::sync::{Arc, Mutex};

use super::journal_api::{handle_crash_ack, handle_crashes, handle_journal};
use super::MAX_JSON_BODY;
use super::{drain_small_body, query_param, read_body_to_json};
use crate::recording::{now_secs, RecordingState};

pub(crate) fn handle_system(
    request: tiny_http::Request,
    recording: bool,
    elapsed: u64,
    mode: &str,
) {
    json_response(
        request,
        json!({
            "ok": true,
            "system": crate::system::snapshot(recording, elapsed, mode),
        }),
        200,
    );
}

pub(crate) fn handle_system_check(
    request: tiny_http::Request,
    body: serde_json::Value,
    recording: bool,
) {
    let probe_audio = body
        .get("probe_audio")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    let include_optional = body
        .get("include_optional")
        .and_then(|x| x.as_bool())
        .unwrap_or(true);
    json_response(
        request,
        crate::system::check(probe_audio, recording, include_optional),
        200,
    );
}

pub(crate) fn handle_system_open(request: tiny_http::Request, body: serde_json::Value) {
    let target = body.get("target").and_then(|x| x.as_str()).unwrap_or("");
    match crate::system::open_target(target) {
        Ok(()) => json_response(request, json!({"ok": true}), 200),
        Err(e) => json_response(request, json!({"ok": false, "error": e}), 400),
    }
}
pub(super) fn dispatch(
    mut request: tiny_http::Request,
    method: &tiny_http::Method,
    path: &str,
    query: &str,
    state: &Arc<Mutex<RecordingState>>,
) {
    match (method, path) {
        (tiny_http::Method::Post, "/api/log") => {
            let mut s = String::new();
            let _ = request
                .as_reader()
                .take(MAX_JSON_BODY)
                .read_to_string(&mut s);
            crate::note!("[UI_LOG] {s}");
            json_response(request, json!({"ok": true}), 200);
        }
        (tiny_http::Method::Get, "/api/system") => {
            let (recording, elapsed, mode) = {
                let st = crate::recording::effective_state(state);
                let elapsed = if st.is_recording {
                    now_secs().saturating_sub(st.start_time)
                } else {
                    0
                };
                (st.is_recording, elapsed, st.mode.clone())
            };
            handle_system(request, recording, elapsed, &mode);
        }
        (tiny_http::Method::Post, "/api/system/check") => {
            let body = read_body_to_json(&mut request);
            let recording = crate::recording::effective_state(state).is_recording
                || crate::recording::is_lifecycle_in_flight();
            handle_system_check(request, body, recording);
        }
        (tiny_http::Method::Post, "/api/system/open") => {
            let body = read_body_to_json(&mut request);
            handle_system_open(request, body);
        }
        (tiny_http::Method::Get, "/api/journal") => {
            let limit = query_param(query, "limit")
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(20);
            let (active, current_file) = {
                let st = crate::recording::effective_state(state);
                (
                    (st.is_recording || crate::recording::is_lifecycle_in_flight())
                        .then(|| st.session_id.clone())
                        .flatten(),
                    st.current_file.clone(),
                )
            };
            handle_journal(request, limit, active.as_deref(), current_file.as_deref());
        }
        (tiny_http::Method::Get, "/api/crashes") => {
            handle_crashes(request);
        }
        (tiny_http::Method::Post, "/api/crashes/ack") => {
            let body = read_body_to_json(&mut request);
            handle_crash_ack(request, &body);
        }
        (tiny_http::Method::Post, "/api/diagnostics") => {
            // Тело не нужно: читаем не больше строки, чтобы клиент не ждал.
            drain_small_body(&mut request);
            match crate::diagnostics::collect(false) {
                Ok(path) => json_response(
                    request,
                    json!({
                        "ok": true,
                        "path": path.to_string_lossy(),
                    }),
                    200,
                ),
                Err(e) => json_response(request, json!({"ok": false, "error": e}), 500),
            }
        }
        (tiny_http::Method::Post, "/api/diagnostics/open") => {
            drain_small_body(&mut request);
            let dir = crate::diagnostics::output_dir();
            let _ = std::fs::create_dir_all(&dir);
            crate::opener_url(&dir.to_string_lossy());
            json_response(request, json!({"ok": true}), 200);
        }
        _ => {
            let resp = tiny_http::Response::from_string("Not Found").with_status_code(404);
            let _ = request.respond(resp);
        }
    }
}
