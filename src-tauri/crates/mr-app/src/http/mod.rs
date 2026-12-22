pub(crate) mod export_dialog;
pub(crate) mod files;
pub(crate) mod journal_api;
pub(crate) mod media;
pub(crate) mod metrics_api;
pub(crate) mod people;
pub(crate) mod summary_api;
pub(crate) mod system_api;
pub(crate) mod transcribe_api;
#[cfg(feature = "onnx")]
pub(crate) mod transcript_edit;
pub(crate) mod update;

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use mr_audio::get_audio_devices_info;
use mr_packs as packs;
use serde_json::json;

use self::export_dialog::handle_save_dialog;
use self::files::{
    handle_attach_video, handle_extract_audio, handle_recording_delete, handle_recording_rename,
    handle_upload,
};
use self::journal_api::{handle_crash_ack, handle_crashes, handle_journal};
use self::media::{
    header_value, local_request_allowed, recordings_list, serve_audio_file, serve_media_snippet,
};
use self::metrics_api::{serve_metrics, serve_reset_baseline};
use self::people::{
    handle_people_add, handle_people_move, handle_voiceprint_delete,
    handle_voiceprint_learn_sample, handle_voiceprint_sample_delete, handle_voiceprint_save,
    load_all_voiceprints, load_external_people, lock_people, read_people_list, remove_person,
    same_name, save_external_people, serve_voiceprint_detail, update_people,
};
use self::system_api::{handle_system, handle_system_check, handle_system_open};
use self::transcribe_api::{
    handle_hotwords_save, handle_models_cancel, handle_models_remove, handle_models_update,
    handle_transcribe_start, serve_hotwords, serve_transcribe_stream, serve_transcript,
};
#[cfg(feature = "onnx")]
use self::transcribe_api::{handle_queue_clear, handle_queue_get, handle_queue_remove};
#[cfg(feature = "onnx")]
use self::transcript_edit::handle_transcript_edit;
#[cfg(not(feature = "onnx"))]
fn handle_transcript_edit(request: tiny_http::Request, _body: serde_json::Value) {
    json_response(
        request,
        json!({"ok": false, "error": "Правка расшифровки недоступна: сборка без onnx"}),
        501,
    );
}
use self::update::{
    handle_update_apply, handle_update_check, handle_update_progress, handle_update_skip,
    handle_update_state,
};
use crate::config::{
    app_data_dir, configured_auto_detect_mode, configured_auto_transcribe, configured_record_mode,
    record_mode_explicit, save_auto_detect_mode, save_auto_transcribe, save_dir, save_record_mode,
    static_dir, AutoDetectMode,
};
use crate::recording::now_secs;
use crate::recording::{start_recording, stop_recording, RecordingState};

const DONATE_TIPS_URL: &str = "https://tips.tips/000490393";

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

/// Импорт из .voicepack.zip/.json отдельным пакетом: чужой импорт не должен затирать свои голоса.
fn handle_voicepacks_import(mut request: tiny_http::Request) {
    const MAX_PACK: u64 = 256 * 1024 * 1024;
    if let Some(cl) = media::header_value(&request, "Content-Length") {
        if cl
            .trim()
            .parse::<u64>()
            .map(|n| n > MAX_PACK)
            .unwrap_or(false)
        {
            json_response(
                request,
                json!({"ok": false, "error": "Пакет больше 256 МБ"}),
                413,
            );
            return;
        }
    }
    let raw = media::header_value(&request, "X-Filename")
        .unwrap_or_else(|| "pack.voicepack.zip".to_string());
    let ext = if raw.to_lowercase().ends_with(".json") {
        "json"
    } else if raw.to_lowercase().ends_with(".zip") {
        "zip"
    } else {
        json_response(
            request,
            json!({"ok": false, "error": "Нужен .voicepack.zip или .voicepack.json"}),
            400,
        );
        return;
    };
    struct TempFileGuard(std::path::PathBuf);
    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let part = TempFileGuard(mr_packs::packs_root_dir(&app_data_dir()).join(format!(
        ".import-{}-{:?}-{nanos}.{ext}",
        std::process::id(),
        std::thread::current().id()
    )));
    let mut out = match std::fs::File::create(&part.0) {
        Ok(f) => f,
        Err(e) => {
            json_response(
                request,
                json!({"ok": false, "error": format!("Не удалось принять файл: {e}")}),
                500,
            );
            return;
        }
    };
    let mut reader = request.as_reader();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        match std::io::Read::read(&mut reader, &mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total += n as u64;
                if total > MAX_PACK {
                    json_response(
                        request,
                        json!({"ok": false, "error": "Пакет больше 256 МБ"}),
                        413,
                    );
                    return;
                }
                if std::io::Write::write_all(&mut out, &buf[..n]).is_err() {
                    json_response(
                        request,
                        json!({"ok": false, "error": "Не удалось записать файл"}),
                        500,
                    );
                    return;
                }
            }
            Err(e) => {
                json_response(
                    request,
                    json!({"ok": false, "error": format!("Ошибка чтения: {e}")}),
                    400,
                );
                return;
            }
        }
    }
    drop(out);
    let res = packs::import_pack_with_space(
        &app_data_dir(),
        &part.0,
        false,
        crate::voiceprints::EMBEDDING_SPACE,
    );
    drop(part);
    match res {
        Ok(info) => {
            json_response(request, json!({"ok": true, "pack": info}), 200);
        }
        Err(e) => {
            json_response(
                request,
                json!({"ok": false, "error": format!("Не удалось импортировать пакет: {e}")}),
                400,
            );
        }
    }
}

/// Пути строит сервер из pack_id и имени файла, `..` невозможны.
fn serve_pack_snippet(request: tiny_http::Request, query: &str) {
    let pack_id = query_param(query, "pack_id").unwrap_or_default();
    let file = query_param(query, "file").unwrap_or_default();
    if !pack_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        json_response(request, json!({"ok": false, "error": "Bad pack_id"}), 400);
        return;
    }
    if file.contains('/') || file.contains('\\') || !file.ends_with(".wav") {
        json_response(request, json!({"ok": false, "error": "Bad file"}), 400);
        return;
    }
    let dir = if pack_id.is_empty() {
        app_data_dir()
    } else {
        mr_packs::packs_root_dir(&app_data_dir()).join(&pack_id)
    };
    let path = dir.join("snippets").join(&file);
    if !path.is_file() {
        json_response(
            request,
            json!({"ok": false, "error": "Сниппет не найден"}),
            404,
        );
        return;
    }
    match std::fs::read(&path) {
        Ok(body) => {
            let resp = tiny_http::Response::from_data(body)
                .with_header(hdr("Content-Type: audio/wav"))
                .with_header(hdr("Cache-Control: no-store"));
            let _ = request.respond(resp);
        }
        Err(_) => {
            json_response(request, json!({"ok": false, "error": "Read error"}), 500);
        }
    }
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
            let mut request = request;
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
                (tiny_http::Method::Get, "/api/status") => {
                    let st = crate::recording::effective_state(&state);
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
                    let query_force = query_param(&query, "force").as_deref() == Some("1");
                    let body = read_body_to_json(&mut request);
                    let force =
                        query_force || body.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
                    match crate::ffmpeg_dl::start_download(force) {
                        Ok(()) => json_response(request, json!({"ok": true}), 200),
                        Err(e) => json_response(request, json!({"ok": false, "error": e}), 409),
                    }
                }
                (tiny_http::Method::Get, "/api/update/state") => {
                    handle_update_state(request);
                }
                (tiny_http::Method::Get, "/api/update/check") => {
                    handle_update_check(
                        request,
                        query_param(&query, "force").as_deref() == Some("1"),
                    );
                }
                (tiny_http::Method::Post, "/api/update/apply") => {
                    let busy = {
                        let st = crate::recording::effective_state(&state);
                        st.is_recording || crate::recording::is_lifecycle_in_flight()
                    };
                    #[cfg(feature = "onnx")]
                    let busy = busy || crate::transcribe::is_transcribe_running();
                    // Старый UI мог прислать тело: вычитываем, чтобы соединение не зависло.
                    let _ = read_body_to_json(&mut request);
                    handle_update_apply(request, busy);
                }
                (tiny_http::Method::Post, "/api/update/skip") => {
                    let body = read_body_to_json(&mut request);
                    handle_update_skip(request, &body);
                }
                (tiny_http::Method::Get, "/api/update/progress") => {
                    handle_update_progress(request);
                }
                (tiny_http::Method::Get, "/api/recordings") => {
                    json_response(request, json!({"recordings": recordings_list()}), 200);
                }
                (tiny_http::Method::Get, "/api/recordings/search") => {
                    let q = query_param(&query, "q").unwrap_or_default();
                    json_response(
                        request,
                        json!({"matches": media::search_recordings(&q)}),
                        200,
                    );
                }
                (tiny_http::Method::Post, "/api/recordings/rename") => {
                    let body = read_body_to_json(&mut request);
                    let path = body.get("path").and_then(|x| x.as_str()).unwrap_or("");
                    let blocked = if active_recording_path(&state, path) {
                        Some("Сначала остановите запись")
                    } else if transcribing_path(path) {
                        Some("Сначала дождитесь окончания расшифровки")
                    } else {
                        None
                    };
                    handle_recording_rename(request, body, blocked);
                }
                (tiny_http::Method::Post, "/api/recordings/delete") => {
                    let body = read_body_to_json(&mut request);
                    let path = body.get("path").and_then(|x| x.as_str()).unwrap_or("");
                    let blocked = if active_recording_path(&state, path) {
                        Some("Сначала остановите запись")
                    } else if transcribing_path(path) {
                        Some("Сначала дождитесь окончания расшифровки")
                    } else {
                        None
                    };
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
                (tiny_http::Method::Post, "/api/log") => {
                    let mut s = String::new();
                    let _ = request
                        .as_reader()
                        .take(MAX_JSON_BODY)
                        .read_to_string(&mut s);
                    crate::note!("[UI_LOG] {s}");
                    json_response(request, json!({"ok": true}), 200);
                }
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
                (tiny_http::Method::Get, "/api/people") => {
                    let payload = {
                        let _people = lock_people();
                        let mut people: Vec<serde_json::Value> = vec![];
                        let mut seen = std::collections::HashSet::new();
                        let packs_list = packs::list_packs(&app_data_dir()).unwrap_or_default();
                        for pack in &packs_list {
                            let pf = pack.path.join("people.json");
                            for mut p in read_people_list(&pf).unwrap_or_default() {
                                let name = p
                                    .get("name")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .trim()
                                    .to_string();
                                if name.is_empty() || !seen.insert(name.to_lowercase()) {
                                    continue;
                                }
                                p["pack_id"] = serde_json::json!(pack.id);
                                p["pack_name"] = serde_json::json!(pack.name);
                                p["pack_enabled"] = serde_json::json!(pack.enabled);
                                p["domain"] = serde_json::json!(pack.id);
                                if p.get("is_external").is_none() {
                                    p["is_external"] = serde_json::json!(false);
                                }
                                people.push(p);
                            }
                        }
                        let mut external = load_external_people();
                        for ext in &external {
                            let name = ext
                                .get("name")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .trim()
                                .to_string();
                            if name.is_empty() || !seen.insert(name.to_lowercase()) {
                                continue;
                            }
                            people.push(json!({
                                "name": ext.get("name"),
                                "role": ext.get("role").and_then(|x| x.as_str()).unwrap_or("Гость"),
                                "pack_id": "default",
                                "pack_name": "Основной профиль",
                                "pack_enabled": true,
                                "domain": "default",
                                "is_external": true
                            }));
                        }
                        let vp_list = load_all_voiceprints();
                        let mut ext_to_sync = Vec::new();
                        for vp in &vp_list {
                            let name = vp
                                .get("name")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .trim()
                                .to_string();
                            if name.is_empty() || !seen.insert(name.to_lowercase()) {
                                continue;
                            }
                            let pack_id = vp
                                .get("pack_id")
                                .and_then(|x| x.as_str())
                                .unwrap_or("default");
                            let pack_name = vp
                                .get("pack_name")
                                .and_then(|x| x.as_str())
                                .unwrap_or("Основной профиль");
                            let item = json!({
                                "name": name,
                                "role": "Участник",
                                "pack_id": pack_id,
                                "pack_name": pack_name,
                                "pack_enabled": true,
                                "domain": pack_id,
                                "is_external": true
                            });
                            people.push(item.clone());
                            ext_to_sync.push(item);
                        }
                        if !ext_to_sync.is_empty() {
                            let mut changed = false;
                            for item in ext_to_sync {
                                let name = item.get("name").and_then(|x| x.as_str()).unwrap_or("");
                                if !external.iter().any(|p| {
                                    same_name(
                                        p.get("name").and_then(|x| x.as_str()).unwrap_or(""),
                                        name,
                                    )
                                }) {
                                    external.push(item);
                                    changed = true;
                                }
                            }
                            if changed {
                                save_external_people(&external);
                            }
                        }
                        let vp_names: Vec<String> = vp_list
                            .iter()
                            .filter_map(|p| {
                                p.get("name")
                                    .and_then(|x| x.as_str())
                                    .map(|s| s.to_string())
                            })
                            .collect();
                        json!({"people": people, "external": external, "voiceprints": vp_names, "packs": packs_list})
                    };
                    json_response(request, payload, 200);
                }
                (tiny_http::Method::Get, "/api/voiceprints") => {
                    let summary: Vec<serde_json::Value> = load_all_voiceprints()
                        .iter()
                        .map(|p| {
                            let total_dur: f64 = p
                                .get("prototypes")
                                .and_then(|x| x.as_array())
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|pr| {
                                            pr.get("duration_sec").and_then(|d| d.as_f64())
                                        })
                                        .sum()
                                })
                                .unwrap_or(0.0);
                            json!({
                                "name": p.get("name"),
                                "samples_count": p.get("samples_count").and_then(|x| x.as_u64()).unwrap_or(1),
                                "total_duration_sec": (total_dur * 10.0).round() / 10.0,
                                "updated_at": p.get("updated_at"),
                            })
                        })
                        .collect();
                    json_response(request, json!({"ok": true, "voiceprints": summary}), 200);
                }
                (tiny_http::Method::Get, "/api/voicepacks") => {
                    let app = app_data_dir();
                    match packs::list_packs(&app) {
                        Ok(list) => json_response(request, json!({"ok": true, "packs": list}), 200),
                        Err(e) => json_response(
                            request,
                            json!({"ok": false, "error": e.to_string()}),
                            500,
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
                (tiny_http::Method::Get, "/api/system") => {
                    let (recording, elapsed, mode) = {
                        let st = crate::recording::effective_state(&state);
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
                    let recording = crate::recording::effective_state(&state).is_recording
                        || crate::recording::is_lifecycle_in_flight();
                    handle_system_check(request, body, recording);
                }
                (tiny_http::Method::Post, "/api/system/open") => {
                    let body = read_body_to_json(&mut request);
                    handle_system_open(request, body);
                }
                (tiny_http::Method::Get, "/api/journal") => {
                    let limit = query_param(&query, "limit")
                        .and_then(|value| value.parse::<usize>().ok())
                        .unwrap_or(20);
                    let (active, current_file) = {
                        let st = crate::recording::effective_state(&state);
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
                (tiny_http::Method::Post, "/api/people/add_external") => {
                    let body = read_body_to_json(&mut request);
                    let name = body
                        .get("name")
                        .and_then(|m| m.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let role = body
                        .get("role")
                        .and_then(|m| m.as_str())
                        .unwrap_or("Гость")
                        .trim()
                        .to_string();
                    if name.is_empty() {
                        json_response(
                            request,
                            json!({"ok": false, "error": "Имя не может быть пустым"}),
                            400,
                        );
                    } else {
                        let _people = lock_people();
                        let mut list = load_external_people();
                        if !list.iter().any(|p| {
                            p.get("name")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .trim()
                                .to_lowercase()
                                == name.to_lowercase()
                        }) {
                            list.push(json!({"name": name, "role": role, "is_external": true}));
                            save_external_people(&list);
                        }
                        json_response(request, json!({"ok": true}), 200);
                    }
                }
                (tiny_http::Method::Post, "/api/people/remove_external") => {
                    let body = read_body_to_json(&mut request);
                    let name = body
                        .get("name")
                        .and_then(|m| m.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_lowercase();
                    let _people = lock_people();
                    let mut list = load_external_people();
                    let before = list.len();
                    list.retain(|p| {
                        p.get("name")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_lowercase()
                            != name
                    });
                    if list.len() != before {
                        save_external_people(&list);
                    }
                    json_response(request, json!({"ok": true}), 200);
                }
                (tiny_http::Method::Post, "/api/people/add") => {
                    let body = read_body_to_json(&mut request);
                    handle_people_add(request, body);
                }
                (tiny_http::Method::Post, "/api/people/move") => {
                    let body = read_body_to_json(&mut request);
                    handle_people_move(request, body);
                }
                (tiny_http::Method::Post, "/api/people/update") => {
                    let body = read_body_to_json(&mut request);
                    let old = body
                        .get("old_name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let name = body
                        .get("name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let role = body
                        .get("role")
                        .and_then(|x| x.as_str())
                        .map(|s| s.trim().to_string());
                    let pack_id = body
                        .get("pack_id")
                        .or_else(|| body.get("target_pack_id"))
                        .or_else(|| body.get("to_pack_id"))
                        .and_then(|x| x.as_str())
                        .map(|s| s.trim().to_string());
                    let from_pack_id = body
                        .get("from_pack_id")
                        .and_then(|x| x.as_str())
                        .map(|s| s.trim().to_string());
                    if old.is_empty() || name.is_empty() {
                        json_response(
                            request,
                            json!({"ok": false, "error": "Укажите имя участника"}),
                            400,
                        );
                    } else if [pack_id.as_deref(), from_pack_id.as_deref()]
                        .into_iter()
                        .flatten()
                        .filter(|id| !id.is_empty())
                        .any(|id| mr_packs::validate_pack_id(id).is_err())
                    {
                        json_response(
                            request,
                            json!({"ok": false, "error": "Недопустимый идентификатор пакета"}),
                            400,
                        );
                    } else {
                        let ok = update_people(
                            &old,
                            &name,
                            role.as_deref(),
                            pack_id.as_deref(),
                            from_pack_id.as_deref(),
                        );
                        json_response(
                            request,
                            json!({"ok": ok, "error": if ok { "" } else { "Участник не найден" } }),
                            if ok { 200 } else { 404 },
                        );
                    }
                }
                (tiny_http::Method::Post, "/api/people/remove") => {
                    let body = read_body_to_json(&mut request);
                    let name = body
                        .get("name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    // Одноимённые участники в разных пакетах — разные люди, поэтому
                    // без pack_id удаление идёт по всем пакетам (старый контракт).
                    let pack_id = body
                        .get("pack_id")
                        .and_then(|x| x.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if name.is_empty() {
                        json_response(
                            request,
                            json!({"ok": false, "error": "Имя не может быть пустым"}),
                            400,
                        );
                    } else {
                        let ok = remove_person(&name, pack_id.as_deref());
                        json_response(
                            request,
                            json!({"ok": ok, "error": if ok { "" } else { "Участник не найден" } }),
                            if ok { 200 } else { 404 },
                        );
                    }
                }
                (tiny_http::Method::Post, "/api/voiceprints/save") => {
                    let body = read_body_to_json(&mut request);
                    handle_voiceprint_save(request, body);
                }
                (tiny_http::Method::Post, "/api/voiceprints/learn_sample") => {
                    let body = read_body_to_json(&mut request);
                    handle_voiceprint_learn_sample(request, body);
                }
                (tiny_http::Method::Post, "/api/voiceprints/delete") => {
                    let body = read_body_to_json(&mut request);
                    handle_voiceprint_delete(request, body);
                }
                (tiny_http::Method::Get, "/api/voiceprints/detail") => {
                    serve_voiceprint_detail(request, &query);
                }
                (tiny_http::Method::Post, "/api/voiceprints/delete_sample") => {
                    let body = read_body_to_json(&mut request);
                    handle_voiceprint_sample_delete(request, body);
                }
                (tiny_http::Method::Post, "/api/voicepacks/import") => {
                    handle_voicepacks_import(request);
                }
                (tiny_http::Method::Post, "/api/voicepacks/delete") => {
                    let body = read_body_to_json(&mut request);
                    let pack_id = body
                        .get("pack_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    match packs::delete_pack(&app_data_dir(), &pack_id) {
                        Ok(true) => json_response(request, json!({"ok": true}), 200),
                        Ok(false) => json_response(
                            request,
                            json!({"ok": false, "error": "Пакет не найден. Базовый пакет удалить нельзя — выключите его или удалите голоса по одному."}),
                            400,
                        ),
                        Err(e) => json_response(
                            request,
                            json!({"ok": false, "error": e.to_string()}),
                            400,
                        ),
                    }
                }
                (tiny_http::Method::Get, "/api/voicepacks/snippet") => {
                    serve_pack_snippet(request, &query);
                }
                (tiny_http::Method::Post, "/api/voicepacks/toggle") => {
                    let body = read_body_to_json(&mut request);
                    let pack_id = body
                        .get("pack_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let enabled = body
                        .get("enabled")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    match packs::set_pack_enabled(&app_data_dir(), &pack_id, enabled) {
                        Ok(_) => json_response(request, json!({"ok": true}), 200),
                        Err(e) => json_response(
                            request,
                            json!({"ok": false, "error": e.to_string()}),
                            400,
                        ),
                    }
                }
                (tiny_http::Method::Post, "/api/voicepacks/create") => {
                    let body = read_body_to_json(&mut request);
                    let name = body
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Новый пакет")
                        .trim()
                        .to_string();
                    match packs::create_pack_with_space(
                        &app_data_dir(),
                        &name,
                        "",
                        crate::voiceprints::EMBEDDING_SPACE,
                    ) {
                        Ok(info) => json_response(request, json!({"ok": true, "pack": info}), 200),
                        Err(e) => json_response(
                            request,
                            json!({"ok": false, "error": e.to_string()}),
                            500,
                        ),
                    }
                }
                (tiny_http::Method::Post, "/api/voicepacks/export") => {
                    let body = read_body_to_json(&mut request);
                    let pack_id = body
                        .get("pack_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let out = save_dir().join(format!("{pack_id}.voicepack.zip"));
                    match packs::export_pack(&app_data_dir(), &pack_id, &out, false) {
                        Ok(p) => json_response(
                            request,
                            json!({"ok": true, "path": p.to_string_lossy()}),
                            200,
                        ),
                        Err(e) => json_response(
                            request,
                            json!({"ok": false, "error": e.to_string()}),
                            500,
                        ),
                    }
                }
                (tiny_http::Method::Post, "/api/media/extract_audio") => {
                    let body = read_body_to_json(&mut request);
                    handle_extract_audio(request, body);
                }
                (tiny_http::Method::Get, "/api/media/snippet") => {
                    serve_media_snippet(request, &query);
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
                        let res = start_recording(&state, mode, screen);
                        json_response(request, res, 200);
                    }
                }
                (tiny_http::Method::Post, "/api/record/stop") => {
                    let body = read_body_to_json(&mut request);
                    let defer = body
                        .get("defer_autotranscribe")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let res = stop_recording(&state, defer);
                    json_response(request, res, 200);
                }
                (tiny_http::Method::Post, "/api/recording/attach_video") => {
                    let audio = header_value(&request, "X-Audio-Path").unwrap_or_default();
                    let blocked = active_recording_path(&state, &audio);
                    handle_attach_video(request, blocked);
                }
                (tiny_http::Method::Get, "/api/hotwords") => {
                    serve_hotwords(request);
                }
                (tiny_http::Method::Post, "/api/hotwords") => {
                    let body = read_body_to_json(&mut request);
                    handle_hotwords_save(request, body);
                }
                (tiny_http::Method::Get, "/api/transcript") => {
                    serve_transcript(request, &query);
                }
                (tiny_http::Method::Get, "/api/transcript/metrics") => {
                    serve_metrics(request, &query);
                }
                (tiny_http::Method::Delete, "/api/metrics/baseline") => {
                    serve_reset_baseline(request);
                }
                (tiny_http::Method::Post, "/api/transcript/edit") => {
                    let body = read_body_to_json(&mut request);
                    handle_transcript_edit(request, body);
                }
                (tiny_http::Method::Post, "/api/export/save_dialog") => {
                    handle_save_dialog(request, &query);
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
                    let recording = crate::recording::effective_state(&state).is_recording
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
                        let st = crate::recording::effective_state(&state);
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
                        let st = crate::recording::effective_state(&state);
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
        });
    }
    true
}

// Полные реализации подключаются за cargo-фичей `tauri-ui` (Tauri v2 плагины).
// Здесь — кроссплатформенные файловые реализации, достаточные для прод-использования
// без WebView: одиночный экземпляр через TCP-сокет, автозапуск через .desktop/LaunchAgent.

#[cfg(test)]
mod tests;
