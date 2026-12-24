mod source;

#[cfg(feature = "tauri-ui")]
mod self_update;

#[cfg(not(feature = "tauri-ui"))]
mod self_update {
    use serde_json::{json, Value};

    pub(super) fn available() -> bool {
        false
    }

    pub(super) fn apply() -> Result<(), String> {
        Err("Автообновление доступно в установленной сборке — скачайте новую версию со страницы релиза".to_string())
    }

    pub(super) fn progress() -> Value {
        json!({
            "running": false,
            "stage": "idle",
            "pct": 0,
            "downloaded": 0,
            "total": 0,
            "version": null,
            "error": null,
            "error_code": null,
        })
    }
}

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::json_response;
use super::{query_param, read_body_to_json};
use crate::recording::RecordingState;
use crate::version::version_is_newer;
use source::fetch_latest;
use std::sync::Arc;

const CACHE_TTL: Duration = Duration::from_secs(3600);

type Cache = Mutex<Option<(Instant, Value)>>;

fn cache() -> &'static Cache {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// Ручная проверка обновлений не чаще раза в 5 секунд: защита от долбёжки
/// GitHub повторными нажатиями.
fn force_allowed() -> bool {
    static LAST_FORCE: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();
    let now = Instant::now();
    let mut last = LAST_FORCE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|at| now.duration_since(at) < Duration::from_secs(5)) {
        return false;
    }
    *last = Some(now);
    true
}

fn save_last_check(info: &Value) {
    let latest = info
        .get("latest")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    crate::config::update_config(|cfg| {
        cfg["last_update_check"] = json!({
            "at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "current": env!("CARGO_PKG_VERSION"),
            "latest": latest,
            "is_newer": version_is_newer(&latest, env!("CARGO_PKG_VERSION")),
        });
    });
}

fn skipped_version() -> Option<String> {
    crate::config::load_config()
        .get("skipped_update_version")
        .and_then(|x| x.as_str())
        .map(str::to_string)
}

fn resolve_latest(
    force_requested: bool,
    fetch: impl FnOnce() -> Result<Value, source::UpdateError>,
) -> Result<Value, source::UpdateError> {
    let force = force_requested && force_allowed();
    let cached_entry = cache().lock().ok().and_then(|g| g.as_ref().cloned());
    let cached = match cached_entry {
        Some(_) if force => None,
        // Троттлинг force: отдаём прошлый результат, даже если кэш просрочен.
        Some((_, v)) if force_requested => Some(v),
        Some((at, v)) if at.elapsed() < CACHE_TTL => Some(v),
        _ => None,
    };
    match cached {
        Some(v) => Ok(v),
        None => fetch().inspect(|v| {
            if let Ok(mut g) = cache().lock() {
                *g = Some((Instant::now(), v.clone()));
            }
            save_last_check(v);
        }),
    }
}

pub(crate) fn handle_update_check(request: tiny_http::Request, force: bool) {
    let current = env!("CARGO_PKG_VERSION");
    let latest = resolve_latest(force, fetch_latest);
    match latest {
        Ok(info) => {
            let latest = info.get("latest").and_then(|x| x.as_str()).unwrap_or("");
            let skipped = skipped_version();
            json_response(
                request,
                json!({
                    "ok": true,
                    "current": current,
                    "latest": latest,
                    "is_newer": version_is_newer(latest, current),
                    "self_update": self_update::available(),
                    "install_mode": if self_update::available() { "self" } else { "manual" },
                    "url": info.get("url"),
                    "name": info.get("name"),
                    "tag": info.get("tag"),
                    "date": info.get("date"),
                    "notes": info.get("notes"),
                    "notes_truncated": info.get("notes_truncated"),
                    "size_bytes": info.get("size_bytes"),
                    "source": info.get("source"),
                    "stale": false,
                    "skipped": skipped.as_deref() == Some(latest),
                    "skipped_version": skipped,
                    "error_code": Value::Null,
                    "retryable": false,
                    "hint": Value::Null,
                }),
                200,
            );
        }
        Err(e) => {
            let cached = crate::config::load_config()
                .get("last_update_check")
                .cloned()
                .unwrap_or(Value::Null);
            let stale = !cached.is_null();
            let mut body = e.json();
            body["ok"] = json!(false);
            body["current"] = json!(current);
            body["self_update"] = json!(self_update::available());
            body["install_mode"] = json!(if self_update::available() {
                "self"
            } else {
                "manual"
            });
            body["skipped_version"] = json!(skipped_version());
            body["cached"] = cached;
            body["stale"] = json!(stale);
            json_response(request, body, 200);
        }
    }
}

pub(crate) fn handle_update_state(request: tiny_http::Request) {
    let current = env!("CARGO_PKG_VERSION");
    let cfg = crate::config::load_config();
    let mut last_check = cfg.get("last_update_check").cloned().unwrap_or(Value::Null);
    if let Some(obj) = last_check.as_object_mut() {
        obj.insert("stale".to_string(), json!(false));
        if obj.get("current").and_then(|x| x.as_str()) != Some(current) {
            obj.insert("stale".to_string(), json!(true));
        }
    }
    let mut attempt = cfg.get("update_attempt").cloned().unwrap_or(Value::Null);
    if let Some(obj) = attempt.as_object_mut() {
        let from = obj.get("from").and_then(|x| x.as_str()).unwrap_or("");
        let to = obj.get("to").and_then(|x| x.as_str()).unwrap_or("");
        let outcome = obj.get("outcome").and_then(|x| x.as_str()).unwrap_or("");
        if outcome == "started" {
            if current == to {
                obj.insert("outcome".to_string(), json!("installed"));
            } else if current == from {
                obj.insert("outcome".to_string(), json!("not_confirmed"));
            }
        }
    }
    json_response(
        request,
        json!({
            "ok": true,
            "current": current,
            "self_update": self_update::available(),
            "install_mode": if self_update::available() { "self" } else { "manual" },
            "last_check": last_check,
            "skipped_version": skipped_version(),
            "last_attempt": attempt,
        }),
        200,
    );
}

pub(crate) fn handle_update_skip(request: tiny_http::Request, body: &Value) {
    let version = body.get("version").and_then(|x| x.as_str()).map(str::trim);
    crate::config::update_config(|cfg| match version {
        Some(v) if !v.is_empty() => cfg["skipped_update_version"] = json!(v),
        _ => {
            if let Some(obj) = cfg.as_object_mut() {
                obj.remove("skipped_update_version");
            }
        }
    });
    json_response(
        request,
        json!({"ok": true, "skipped_version": version.filter(|v| !v.is_empty())}),
        200,
    );
}

fn save_attempt(from: &str, to: &str, outcome: &str) {
    crate::config::update_config(|cfg| {
        cfg["update_attempt"] = json!({
            "from": from,
            "to": to,
            "started_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "outcome": outcome,
        });
    });
}

pub(crate) fn handle_update_apply(request: tiny_http::Request, busy: bool) {
    if !self_update::available() {
        json_response(
            request,
            json!({
                "ok": false,
                "error": "Эта сборка не обновляется сама — скачайте пакет со страницы релиза.",
                "error_code": "not_supported_build",
                "stage": "apply",
                "retryable": false,
                "hint": "Обновление доступно в установленной сборке (AppImage, .app, NSIS).",
            }),
            200,
        );
        return;
    }
    if busy {
        json_response(
            request,
            json!({
                "ok": false,
                "error": "Сначала остановите запись или дождитесь окончания расшифровки.",
                "error_code": "busy_recording",
                "stage": "apply",
                "retryable": true,
                "hint": "Остановите запись и повторите.",
            }),
            409,
        );
        return;
    }
    let to = crate::config::load_config()
        .get("last_update_check")
        .and_then(|x| x.get("latest"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    save_attempt(env!("CARGO_PKG_VERSION"), &to, "started");
    match self_update::apply() {
        Ok(()) => json_response(
            request,
            json!({"ok": true, "version": to, "stage": "starting"}),
            200,
        ),
        Err(e) => {
            save_attempt(env!("CARGO_PKG_VERSION"), &to, "failed");
            json_response(
                request,
                json!({
                    "ok": false,
                    "error": e,
                    "error_code": "install_failed",
                    "stage": "apply",
                    "retryable": true,
                    "hint": "Текущая версия продолжает работать. Повторите или скачайте пакет вручную.",
                }),
                200,
            )
        }
    }
}

pub(crate) fn handle_update_progress(request: tiny_http::Request) {
    json_response(request, self_update::progress(), 200);
}

pub(crate) fn available_for_status() -> bool {
    self_update::available()
}

#[cfg(feature = "tauri-ui")]
pub(crate) fn set_app(app: tauri::AppHandle) {
    self_update::set_app(app);
}

pub(super) fn dispatch(
    mut request: tiny_http::Request,
    method: &tiny_http::Method,
    path: &str,
    query: &str,
    state: &Arc<Mutex<RecordingState>>,
) {
    match (method, path) {
        (tiny_http::Method::Get, "/api/update/state") => {
            handle_update_state(request);
        }
        (tiny_http::Method::Get, "/api/update/check") => {
            handle_update_check(request, query_param(query, "force").as_deref() == Some("1"));
        }
        (tiny_http::Method::Post, "/api/update/apply") => {
            let busy = {
                let st = crate::recording::effective_state(state);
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
        _ => {
            let resp = tiny_http::Response::from_string("Not Found").with_status_code(404);
            let _ = request.respond(resp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CacheReset;
    impl Drop for CacheReset {
        fn drop(&mut self) {
            *cache().lock().unwrap() = None;
        }
    }

    #[test]
    fn cache_hit_does_not_write_config_json() {
        let env = crate::TempDataDir::new("upd-cache");
        let _reset = CacheReset;
        *cache().lock().unwrap() = None;

        let fake = json!({
            "latest": "9.9.9",
            "tag": "v9.9.9",
            "url": "https://example.invalid/v9.9.9",
            "name": "v9.9.9",
            "date": null,
            "notes": "",
            "notes_truncated": false,
            "size_bytes": null,
            "source": "latest_json"
        });
        let got = resolve_latest(false, || Ok(fake)).unwrap();
        assert_eq!(got["latest"], "9.9.9");
        let cfg_path = env.path().join("config.json");
        assert!(
            cfg_path.exists(),
            "первый запрос обязан сохранить last_update_check"
        );
        std::fs::remove_file(&cfg_path).unwrap();

        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let client = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let mut s = std::net::TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
            s.write_all(
                b"GET /api/update/check HTTP/1.0\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
            let mut raw = Vec::new();
            s.read_to_end(&mut raw).unwrap();
            let text = String::from_utf8_lossy(&raw).into_owned();
            let bstart = text.find("\r\n\r\n").unwrap() + 4;
            serde_json::from_slice::<Value>(&raw[bstart..]).unwrap()
        });
        handle_update_check(server.recv().unwrap(), false);
        let resp = client.join().unwrap();
        assert_eq!(
            (resp["ok"].as_bool(), resp["latest"].as_str()),
            (Some(true), Some("9.9.9"))
        );
        assert!(
            !cfg_path.exists(),
            "попадание в кэш не должно перезаписывать config.json"
        );
    }
}
