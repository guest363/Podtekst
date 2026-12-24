pub(crate) mod export_dialog;
pub(crate) mod files;
pub(crate) mod journal_api;
pub(crate) mod media;
pub(crate) mod metrics_api;
pub(crate) mod people;
mod people_api;
mod record_api;
mod status_api;
pub(crate) mod summary_api;
pub(crate) mod system_api;
pub(crate) mod transcribe_api;
mod transcribe_routes;
#[cfg(feature = "onnx")]
pub(crate) mod transcript_edit;
pub(crate) mod update;
mod voicepacks_api;

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::json;

use self::media::{local_request_allowed, serve_audio_file};
use crate::config::static_dir;
use crate::recording::RecordingState;

/// Защита активной записи: сравниваем канонизированные пути, а не строки —
/// `…/./файл.wav` и симлинк на каталог указывают на тот же файл.
fn active_recording_path(state: &Arc<Mutex<RecordingState>>, path: &str) -> bool {
    let current = {
        let st = crate::recording::effective_state(state);
        if !st.is_recording && !crate::recording::is_lifecycle_in_flight() {
            return false;
        }
        match st.current_file.clone() {
            Some(current) => current,
            None => return false,
        }
    };
    same_file(Path::new(&current), path)
}

fn same_file(current: &Path, candidate: &str) -> bool {
    canonical(current) == canonical(Path::new(candidate.trim()))
}

/// Файл сейчас расшифровывается: переименование/удаление осиротит sidecar-артефакты.
fn transcribing_path(path: &str) -> bool {
    #[cfg(feature = "onnx")]
    {
        crate::transcribe::is_transcribe_running()
            && same_file(Path::new(&crate::transcribe::transcribing_file()), path)
    }
    #[cfg(not(feature = "onnx"))]
    {
        let _ = path;
        false
    }
}

fn recording_blocked(state: &Arc<Mutex<RecordingState>>, path: &str) -> Option<&'static str> {
    if active_recording_path(state, path) {
        Some("Сначала остановите запись")
    } else if transcribing_path(path) {
        Some("Сначала дождитесь окончания расшифровки")
    } else {
        None
    }
}

fn canonical(path: &Path) -> std::path::PathBuf {
    path.canonicalize()
        .unwrap_or_else(|_| match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => parent
                .canonicalize()
                .map(|dir| dir.join(name))
                .unwrap_or_else(|_| path.to_path_buf()),
            _ => path.to_path_buf(),
        })
}

/// Наш ли это сервер на порту: окно не должно открываться на чужой процесс.
pub(crate) const SERVER_HEADER: &str = "X-Podtekst-Server";

pub(super) fn json_response(request: tiny_http::Request, value: serde_json::Value, status: u16) {
    let body = serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_string());
    let resp = tiny_http::Response::from_string(body)
        .with_status_code(status)
        .with_header(hdr("Content-Type: application/json; charset=utf-8"))
        .with_header(hdr(&format!(
            "{SERVER_HEADER}: {}",
            env!("CARGO_PKG_VERSION")
        )))
        .with_header(hdr("Cache-Control: no-store"));
    let _ = request.respond(resp);
}

/// Парсинг строки заголовка без паники: невалидная строка даёт нейтральный
/// заголовок вместо падения единственного потока сервера.
fn hdr(line: &str) -> tiny_http::Header {
    line.parse::<tiny_http::Header>().unwrap_or_else(|_| {
        "X-Unknown: ?"
            .parse::<tiny_http::Header>()
            .expect("константный заголовок валиден")
    })
}

/// Тело статики: сначала диск (dev), иначе вшитая в бинарник копия.
/// Нужно для запуска не из корня репо (ярлык, трей, автозапуск) — иначе окно показывает 404.
/// Разрешён только корень static/ и js/ без `..`.
pub(crate) fn static_body(rel: &str) -> Option<(&'static str, Vec<u8>)> {
    let rel = percent_decode(rel.trim_start_matches('/'));
    if rel.is_empty()
        || rel.contains("..")
        || rel.starts_with('/')
        || rel.starts_with('\\')
        // Буква диска Windows (`C:`) на Unix не считается абсолютным путём.
        || rel.as_bytes().get(1) == Some(&b':')
        || std::path::Path::new(&rel).is_absolute()
    {
        return None;
    }
    let rel_path = std::path::Path::new(&rel);
    let kind: &'static str = if rel.ends_with(".js") {
        "application/javascript; charset=utf-8"
    } else if rel.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if rel == "index.html" {
        "text/html; charset=utf-8"
    } else if rel == "favicon.svg" {
        "image/svg+xml"
    } else if rel == "icon.png" {
        "image/png"
    } else {
        return None;
    };
    const FALLBACK_INDEX: &[u8] = include_bytes!("../../../../../ui/web/static/index.html");
    const FALLBACK_FAVICON: &[u8] = include_bytes!("../../../../../ui/web/static/favicon.svg");
    const FALLBACK_ICON: &[u8] = include_bytes!("../../../../../ui/web/static/icon.png");
    const FALLBACK_CSS: &[(&str, &[u8])] = &[(
        "css/app.css",
        include_bytes!("../../../../../ui/web/static/css/app.css"),
    )];
    const FALLBACK_JS: &[(&str, &[u8])] = &[(
        "js/app.js",
        include_bytes!("../../../../../ui/web/static/js/app.js"),
    )];
    let dir = static_dir();
    // Сначала канонизируем каталог и кандидата: иначе `%2e%2e` или симлинк
    // выводят за пределы ui/web/static.
    let disk = dir.canonicalize().ok().and_then(|root| {
        let candidate = dir.join(rel_path).canonicalize().ok()?;
        if candidate.starts_with(&root) {
            std::fs::read(&candidate).ok()
        } else {
            None
        }
    });
    let body = disk.or_else(|| {
        if rel == "index.html" {
            Some(FALLBACK_INDEX.to_vec())
        } else if rel == "favicon.svg" {
            Some(FALLBACK_FAVICON.to_vec())
        } else if rel == "icon.png" {
            Some(FALLBACK_ICON.to_vec())
        } else {
            FALLBACK_CSS
                .iter()
                .chain(FALLBACK_JS.iter())
                .find(|(name, _)| *name == rel)
                .map(|(_, bytes)| bytes.to_vec())
        }
    });
    body.map(|b| (kind, b))
}

fn serve_static(request: tiny_http::Request, rel: &str) {
    match static_body(rel) {
        Some((kind, body)) => {
            let resp = tiny_http::Response::from_data(body)
                .with_header(hdr(&format!("Content-Type: {kind}")));
            let _ = request.respond(resp);
        }
        None => {
            let resp = tiny_http::Response::from_string("Not Found").with_status_code(404);
            let _ = request.respond(resp);
        }
    }
}

const MAX_JSON_BODY: u64 = 16 * 1024 * 1024;

pub(super) fn read_body_to_json(request: &mut tiny_http::Request) -> serde_json::Value {
    let mut buf = Vec::new();
    let _ = request
        .as_reader()
        .take(MAX_JSON_BODY)
        .read_to_end(&mut buf);
    serde_json::from_slice(&buf).unwrap_or(json!({}))
}

/// Маршруты без тела: вычитываем не больше строки, чтобы не держать в памяти
/// гигабайт от локального клиента.
fn drain_small_body(request: &mut tiny_http::Request) {
    let mut buf = Vec::new();
    let _ = request.as_reader().take(64 * 1024).read_to_end(&mut buf);
}

const MAX_ACTIVE_REQUESTS: usize = 64;
static ACTIVE_REQUESTS: AtomicUsize = AtomicUsize::new(0);

struct RequestSlot;

impl Drop for RequestSlot {
    fn drop(&mut self) {
        ACTIVE_REQUESTS.fetch_sub(1, Ordering::Relaxed);
    }
}

fn request_slot() -> Option<RequestSlot> {
    if ACTIVE_REQUESTS.fetch_add(1, Ordering::Relaxed) >= MAX_ACTIVE_REQUESTS {
        ACTIVE_REQUESTS.fetch_sub(1, Ordering::Relaxed);
        return None;
    }
    Some(RequestSlot)
}

fn percent_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}

fn query_param(query: &str, key: &str) -> Option<String> {
    form_urlencoded::parse(query.as_bytes()).find_map(|(k, v)| (k == key).then(|| v.into_owned()))
}

/// `false` — порт занят: headless-режим должен выйти с ошибкой, а не сообщать успех.
pub(crate) fn run_http_server(state: Arc<Mutex<RecordingState>>, port: u16) -> bool {
    let server = match tiny_http::Server::http(format!("127.0.0.1:{port}")) {
        Ok(s) => s,
        Err(e) => {
            crate::note!("Не удалось занять порт {port}: {e}");
            return false;
        }
    };
    people::migrate_voiceprints_v3();
    people::sync_voiceprint_people();
    println!("→ Rust-ядро слушает http://127.0.0.1:{port}");
    for request in server.incoming_requests() {
        // Ограничение параллельных потоков до spawn: медленные SSE-клиенты
        // не должны исчерпать память и потоки процесса.
        let Some(slot) = request_slot() else {
            let resp =
                tiny_http::Response::from_string("Service Unavailable").with_status_code(503);
            let _ = request.respond(resp);
            continue;
        };
        // Каждый запрос — в своём потоке: SSE-стрим расшифровки, загрузка
        // гигабайтного файла и медленный клиент больше не замораживают
        // весь API (включая /api/status, который поллит UI).
        let state = state.clone();
        std::thread::spawn(move || {
            let _slot = slot;
            let request = request;
            let url = request.url().to_string();
            let method = request.method().clone();
            let (path, query) = match url.split_once('?') {
                Some((p, q)) => (p.to_string(), q.to_string()),
                None => (url.clone(), String::new()),
            };
            if !local_request_allowed(&request, port) {
                let resp = tiny_http::Response::from_string("Forbidden").with_status_code(403);
                let _ = request.respond(resp);
                return;
            }
            // CORS preflight: своих браузер не спрашивает, чужим отвечаем отказом.
            if method == tiny_http::Method::Options {
                let _ = request.respond(tiny_http::Response::empty(204));
                return;
            }
            if (method == tiny_http::Method::Get || method == tiny_http::Method::Head)
                && path.starts_with("/audio/")
            {
                serve_audio_file(request, &path);
                return;
            }
            match (method.clone(), path.as_str()) {
                (_, p)
                    if p == "/api/summary"
                        || p.starts_with("/api/summary/")
                        || p.starts_with("/api/qa/")
                        || p.starts_with("/api/kb/") =>
                {
                    let recording = crate::recording::effective_state(&state).is_recording
                        || crate::recording::is_lifecycle_in_flight();
                    summary_api::dispatch(request, &method, p, &query, recording);
                }
                (tiny_http::Method::Get, "/") | (tiny_http::Method::Get, "/index.html") => {
                    serve_static(request, "index.html")
                }
                // Любой файл из ui/web/static (css/*, js/*): имена проверяет static_body.
                (tiny_http::Method::Get, p)
                    if !p.starts_with("/api/") && !p.starts_with("/audio/") =>
                {
                    serve_static(request, p)
                }
                (_, p) if p == "/api/transcript/metrics" || p == "/api/metrics/baseline" => {
                    metrics_api::dispatch(request, &method, p, &query);
                }
                (_, p)
                    if p == "/api/update/state"
                        || p == "/api/update/check"
                        || p == "/api/update/apply"
                        || p == "/api/update/skip"
                        || p == "/api/update/progress" =>
                {
                    update::dispatch(request, &method, p, &query, &state);
                }
                (_, p)
                    if p == "/api/log"
                        || p == "/api/system"
                        || p == "/api/system/check"
                        || p == "/api/system/open"
                        || p == "/api/journal"
                        || p == "/api/crashes"
                        || p == "/api/crashes/ack"
                        || p == "/api/diagnostics"
                        || p == "/api/diagnostics/open" =>
                {
                    system_api::dispatch(request, &method, p, &query, &state);
                }
                (_, p)
                    if p == "/api/status"
                        || p == "/api/tools/ffmpeg/download"
                        || p == "/api/support/info"
                        || p == "/api/support/dismiss" =>
                {
                    status_api::dispatch(request, &method, p, &query, &state);
                }
                (_, p)
                    if p == "/api/voicepacks"
                        || p == "/api/voicepacks/import"
                        || p == "/api/voicepacks/delete"
                        || p == "/api/voicepacks/snippet"
                        || p == "/api/voicepacks/toggle"
                        || p == "/api/voicepacks/create"
                        || p == "/api/voicepacks/export" =>
                {
                    voicepacks_api::dispatch(request, &method, p, &query);
                }
                (_, p)
                    if p == "/api/recordings"
                        || p == "/api/recordings/search"
                        || p == "/api/recordings/rename"
                        || p == "/api/recordings/delete"
                        || p == "/api/record/mode"
                        || p == "/api/record/auto_detect"
                        || p == "/api/record/auto_detect/dismiss"
                        || p == "/api/record/start"
                        || p == "/api/record/stop"
                        || p == "/api/recording/attach_video"
                        || p == "/api/media/extract_audio"
                        || p == "/api/media/snippet"
                        || p == "/api/upload" =>
                {
                    record_api::dispatch(request, &method, p, &query, &state);
                }
                (_, p)
                    if p == "/api/people"
                        || p == "/api/voiceprints"
                        || p == "/api/people/add_external"
                        || p == "/api/people/remove_external"
                        || p == "/api/people/add"
                        || p == "/api/people/move"
                        || p == "/api/people/update"
                        || p == "/api/people/remove"
                        || p == "/api/voiceprints/save"
                        || p == "/api/voiceprints/learn_sample"
                        || p == "/api/voiceprints/delete"
                        || p == "/api/voiceprints/detail"
                        || p == "/api/voiceprints/delete_sample" =>
                {
                    people_api::dispatch(request, &method, p, &query);
                }
                (_, p)
                    if p == "/api/transcribe/auto"
                        || p == "/api/models"
                        || p == "/api/hotwords"
                        || p == "/api/transcript"
                        || p == "/api/transcript/edit"
                        || p == "/api/export/save_dialog"
                        || p == "/api/transcribe_stream"
                        || p == "/api/transcribe/start"
                        || p == "/api/models/update"
                        || p == "/api/models/cancel"
                        || p == "/api/models/remove"
                        || p == "/api/transcribe/queue"
                        || p == "/api/transcribe/queue/remove"
                        || p == "/api/transcribe/queue/clear" =>
                {
                    transcribe_routes::dispatch(request, &method, p, &query, &state);
                }
                _ => {
                    let resp = tiny_http::Response::from_string("Not Found").with_status_code(404);
                    let _ = request.respond(resp);
                }
            }
        });
    }
    true
}

// Полные реализации подключаются за cargo-фичей `tauri-ui` (Tauri v2 плагины).
// Здесь — кроссплатформенные файловые реализации, достаточные для прод-использования
// без WebView: одиночный экземпляр через TCP-сокет, автозапуск через .desktop/LaunchAgent.

#[cfg(test)]
mod tests;
