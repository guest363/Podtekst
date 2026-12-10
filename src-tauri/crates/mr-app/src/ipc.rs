use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};

use crate::recording::{start_recording_with_notify, stop_recording_with_notify, RecordingState};

pub(crate) const IPC_PORT: u16 = 48291;

static IPC_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static IPC_TOKEN: Mutex<Option<String>> = Mutex::new(None);

pub(crate) fn init_ipc_token() -> std::io::Result<String> {
    let token = uuid::Uuid::new_v4().simple().to_string();
    *IPC_TOKEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(token.clone());
    let path = crate::config::app_data_dir().join("ipc.token");
    crate::fsutil::write_atomic_private(&path, token.as_bytes())?;
    Ok(token)
}

fn read_ipc_token() -> Option<String> {
    let path = crate::config::app_data_dir().join("ipc.token");
    let token = std::fs::read_to_string(path).ok()?;
    let token = token.trim().to_string();
    (!token.is_empty()).then_some(token)
}

fn tokens_match(expected: &str, actual: &str) -> bool {
    let a = expected.as_bytes();
    let b = actual.as_bytes();
    if a.is_empty() || a.len() != b.len() {
        return false;
    }
    let diff = a
        .iter()
        .zip(b.iter())
        .fold(0u8, |acc, (&x, &y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

/// Без IPC не работают `--toggle` и второй клик: проверка настроек показывает факт, а не константу.
pub(crate) fn mark_active() {
    IPC_ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn is_active() -> bool {
    IPC_ACTIVE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Ответы, которыми отвечает только наш инстанс. Порт 48291 может занять
/// значит нашего приложения на порту нет.
const IPC_REPLIES: &[&str] = &["STOPPED", "STARTED", "OK", "UNKNOWN"];

pub(crate) fn send_ipc(cmd: &str) -> Option<String> {
    send_ipc_to(IPC_PORT, cmd)
}

fn send_ipc_to(port: u16, cmd: &str) -> Option<String> {
    let token = read_ipc_token()?;
    let mut stream = TcpStream::connect(format!("127.0.0.1:{port}")).ok()?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(5)));
    stream
        .write_all(format!("{token} {cmd}\n").as_bytes())
        .ok()?;
    // Читаем до перевода строки: одиночный read() мог получить половину ответа.
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while stream.read(&mut byte).ok()? == 1 {
        if byte[0] == b'\n' {
            break;
        }
        buf.push(byte[0]);
        if buf.len() > 256 {
            break;
        }
    }
    let reply = String::from_utf8_lossy(&buf).trim().to_string();
    // `ERROR: ...` — ответ нашего инстанса (например, микрофон занят):
    // CLI должен показать его, а не запускать второй экземпляр.
    (IPC_REPLIES.contains(&reply.as_str()) || reply.starts_with("ERROR:")).then_some(reply)
}

/// Одна строка протокола: успех — фиксированное слово, отказ — причина.
fn result_reply(res: &serde_json::Value, ok: &str) -> String {
    if res.get("ok").and_then(|x| x.as_bool()) == Some(true) {
        return ok.to_string();
    }
    let err = res
        .get("error")
        .and_then(|x| x.as_str())
        .unwrap_or("не удалось");
    format!("ERROR: {}", err.replace(['\n', '\r'], " "))
}

/// Окно живёт в Tauri-слое, а IPC — в ядре: связываем их callback-ом.
pub(crate) type UiIpcCallback = Box<dyn Fn(&str) + Send + Sync>;
static UI_IPC_CALLBACK: std::sync::OnceLock<Mutex<Option<UiIpcCallback>>> =
    std::sync::OnceLock::new();
/// Окно ещё не открылось, но откроется: команду буферизуем, а не отвечаем отказом.
static UI_EXPECTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PENDING_UI_CMD: Mutex<Option<String>> = Mutex::new(None);

#[cfg(feature = "tauri-ui")]
pub(crate) fn expect_ui() {
    UI_EXPECTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "tauri-ui")]
pub(crate) fn set_ui_ipc_callback(cb: UiIpcCallback) {
    let slot = UI_IPC_CALLBACK.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(cb);
        let pending = PENDING_UI_CMD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let (Some(cmd), Some(cb)) = (pending, guard.as_ref()) {
            cb(&cmd);
        }
    }
}

pub(crate) fn call_ui_ipc(cmd: &str) -> bool {
    if let Some(slot) = UI_IPC_CALLBACK.get() {
        if let Ok(guard) = slot.lock() {
            if let Some(cb) = guard.as_ref() {
                cb(cmd);
                return true;
            }
        }
    }
    if UI_EXPECTED.load(std::sync::atomic::Ordering::Relaxed) {
        // Повторный клик в первые секунды старта: окно откроется и получит команду.
        *PENDING_UI_CMD.lock().unwrap_or_else(|e| e.into_inner()) = Some(cmd.to_string());
        return true;
    }
    false
}

pub(crate) fn handle_ipc_client(stream: TcpStream, state: Arc<Mutex<RecordingState>>) {
    let active = IPC_TOKEN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    handle_ipc_client_with_token(stream, state, active.as_deref());
}

fn handle_ipc_client_with_token(
    mut stream: TcpStream,
    state: Arc<Mutex<RecordingState>>,
    expected_token: Option<&str>,
) {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    // Короткий таймаут: клиент, открывший соединение и молчащий, не должен
    // задерживать команды управления записью.
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(500)));
    while stream.read(&mut byte).is_ok_and(|n| n == 1) {
        if byte[0] == b'\n' || buf.len() > 256 {
            break;
        }
        buf.push(byte[0]);
    }
    let line = String::from_utf8_lossy(&buf);
    let trimmed = line.trim();
    let Some((tok, rest)) = trimmed.split_once(char::is_whitespace) else {
        let _ = stream.write_all(b"UNAUTHORIZED\n");
        return;
    };
    if !expected_token.is_some_and(|expected| tokens_match(expected, tok)) {
        let _ = stream.write_all(b"UNAUTHORIZED\n");
        return;
    }
    let cmd = rest.trim().to_uppercase();
    let resp: String = match cmd.as_str() {
        "TOGGLE" => {
            let res = crate::recording::toggle_recording_with_notify(&state);
            let word = if state.lock().unwrap_or_else(|e| e.into_inner()).is_recording {
                "STARTED"
            } else {
                "STOPPED"
            };
            result_reply(&res, word)
        }
        "START" => result_reply(&start_recording_with_notify(&state), "STARTED"),
        "STOP" => result_reply(&stop_recording_with_notify(&state), "STOPPED"),
        "SHOW" | "HIDE" | "QUIT" => {
            if call_ui_ipc(&cmd) {
                "OK".to_string()
            } else {
                "ERROR: окно недоступно в headless-режиме".to_string()
            }
        }
        "PING" => "OK".to_string(),
        _ => "UNKNOWN".to_string(),
    };
    let _ = stream.write_all(format!("{resp}\n").as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn send_raw(port: u16, msg: &[u8]) -> String {
        let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
        s.write_all(msg).unwrap();
        let _ = s.shutdown(std::net::Shutdown::Write);
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        resp
    }

    #[test]
    fn valid_token_runs_ping_and_token_file_is_private() {
        let _guard = crate::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("mr-ipc-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let prev = std::env::var("MEETING_RECORDER_DATA_DIR").ok();
        std::env::set_var("MEETING_RECORDER_DATA_DIR", &dir);

        let token = init_ipc_token().expect("токен IPC должен записаться");
        assert_eq!(token.len(), 32);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("ipc.token"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(RecordingState::default()));
        let st = state.clone();
        let srv = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle_ipc_client(stream, st);
        });
        assert_eq!(send_ipc_to(port, "PING").as_deref(), Some("OK"));
        srv.join().unwrap();

        *IPC_TOKEN.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Some(p) = prev {
            std::env::set_var("MEETING_RECORDER_DATA_DIR", p);
        } else {
            std::env::remove_var("MEETING_RECORDER_DATA_DIR");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_wrong_token_returns_unauthorized_without_mutating_state() {
        let _guard = crate::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("mr-ipc-unauth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let prev_dir = std::env::var("MEETING_RECORDER_DATA_DIR").ok();
        let prev_fake = std::env::var("MR_FAKE_CAPTURE").ok();
        std::env::set_var("MEETING_RECORDER_DATA_DIR", &dir);
        std::env::set_var("MR_FAKE_CAPTURE", "1");
        std::fs::write(
            dir.join("config.json"),
            serde_json::to_vec(&serde_json::json!({"save_dir": dir.join("rec")})).unwrap(),
        )
        .unwrap();

        let token = init_ipc_token().expect("токен IPC");
        let state = Arc::new(Mutex::new(RecordingState::default()));
        let wrong_case = format!("{} START\n", token.to_uppercase());
        let tok_only = format!("{token}\n");
        let payloads: [&[u8]; 6] = [
            b"PING\n",
            b"START\n",
            b"wrong-token START\n",
            wrong_case.as_bytes(),
            tok_only.as_bytes(),
            b"",
        ];

        for payload in payloads {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let st = state.clone();
            let srv = std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                handle_ipc_client(stream, st);
            });
            let resp = send_raw(port, payload);
            srv.join().unwrap();
            assert_eq!(resp, "UNAUTHORIZED\n");
            let st = state.lock().unwrap_or_else(|e| e.into_inner());
            assert!(!st.is_recording, "состояние записи не должно меняться");
            assert!(st.current_file.is_none());
        }

        // Несовпавший токен на диске не считается валидным ответом клиента.
        std::fs::write(dir.join("ipc.token"), "stale-token").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let st = state.clone();
        let srv = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle_ipc_client(stream, st);
        });
        assert!(send_ipc_to(port, "PING").is_none());
        srv.join().unwrap();

        std::fs::remove_file(dir.join("ipc.token")).unwrap();
        assert!(send_ipc_to(port, "PING").is_none());

        *IPC_TOKEN.lock().unwrap_or_else(|e| e.into_inner()) = None;
        match prev_fake {
            Some(v) => std::env::set_var("MR_FAKE_CAPTURE", v),
            None => std::env::remove_var("MR_FAKE_CAPTURE"),
        }
        match prev_dir {
            Some(v) => std::env::set_var("MEETING_RECORDER_DATA_DIR", v),
            None => std::env::remove_var("MEETING_RECORDER_DATA_DIR"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
