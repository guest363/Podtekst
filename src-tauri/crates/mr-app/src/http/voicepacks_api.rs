use mr_packs as packs;
use serde_json::json;

use super::media;
use super::{hdr, json_response, query_param, read_body_to_json};
use crate::config::{app_data_dir, save_dir};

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
pub(super) fn dispatch(
    mut request: tiny_http::Request,
    method: &tiny_http::Method,
    path: &str,
    query: &str,
) {
    match (method, path) {
        (tiny_http::Method::Get, "/api/voicepacks") => {
            let app = app_data_dir();
            match packs::list_packs(&app) {
                Ok(list) => json_response(request, json!({"ok": true, "packs": list}), 200),
                Err(e) => json_response(request, json!({"ok": false, "error": e.to_string()}), 500),
            }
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
                Err(e) => json_response(request, json!({"ok": false, "error": e.to_string()}), 400),
            }
        }
        (tiny_http::Method::Get, "/api/voicepacks/snippet") => {
            serve_pack_snippet(request, query);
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
                Err(e) => json_response(request, json!({"ok": false, "error": e.to_string()}), 400),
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
                Err(e) => json_response(request, json!({"ok": false, "error": e.to_string()}), 500),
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
                Err(e) => json_response(request, json!({"ok": false, "error": e.to_string()}), 500),
            }
        }
        _ => {
            let resp = tiny_http::Response::from_string("Not Found").with_status_code(404);
            let _ = request.respond(resp);
        }
    }
}
