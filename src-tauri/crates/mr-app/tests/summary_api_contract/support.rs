use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

pub(crate) const CANARY: &str = "CANARY_0123456789abcdef0123456789abcdef";

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

pub(crate) fn http(
    port: u16,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut last_err = String::new();
    for _ in 0..100 {
        match TcpStream::connect(format!("127.0.0.1:{port}")) {
            Ok(mut s) => {
                let _ = s.set_read_timeout(Some(Duration::from_secs(15)));
                let mut req = format!(
                    "{method} {target} HTTP/1.0\r\nHost: 127.0.0.1\r\nConnection: close\r\n"
                );
                for (k, v) in headers {
                    req.push_str(&format!("{k}: {v}\r\n"));
                }
                req.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
                s.write_all(req.as_bytes()).unwrap();
                s.write_all(body).unwrap();
                let mut raw = Vec::new();
                s.read_to_end(&mut raw).unwrap();
                let text = String::from_utf8_lossy(&raw).into_owned();
                let (head, bstart) = text
                    .find("\r\n\r\n")
                    .map(|i| (&text[..i], i + 4))
                    .unwrap_or((text.as_str(), text.len()));
                let mut lines = head.lines();
                let status = lines
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .and_then(|c| c.parse().ok())
                    .unwrap_or(0);
                let hs = lines
                    .filter_map(|l| {
                        l.split_once(':')
                            .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string()))
                    })
                    .collect();
                return (status, hs, raw[bstart..].to_vec());
            }
            Err(e) => {
                last_err = e.to_string();
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    panic!("сервер не поднялся: {last_err}");
}

pub(crate) struct Contract {
    pub(crate) port: u16,
    pub(crate) base: PathBuf,
    pub(crate) rec: PathBuf,
}

impl Drop for Contract {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

impl Contract {
    pub(crate) fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "mr-summary-contract-{}-{nanos}",
            std::process::id()
        ));
        let rec = base.join("rec");
        std::fs::create_dir_all(&rec).unwrap();
        std::fs::write(
            base.join("config.json"),
            serde_json::to_vec(&json!({"save_dir": rec, "auto_transcribe": false})).unwrap(),
        )
        .unwrap();
        std::env::set_var("MEETING_RECORDER_DATA_DIR", &base);
        std::env::set_var("PODTEKST_SUMMARY_ENABLED", "1");
        std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "1");
        std::env::remove_var("SUMMARY_CLASSIFIER_MODE");
        std::env::remove_var("MR_SUMMARY_MODEL");

        let port = free_port();
        mr_app_lib::spawn_test_http_server(port);
        Self { port, base, rec }
    }

    fn call(&self, method: &str, target: &str, body: Value) -> (u16, Value) {
        let bytes = serde_json::to_vec(&body).unwrap();
        let (st, _, raw) = http(
            self.port,
            method,
            target,
            &[("Content-Type", "application/json")],
            &bytes,
        );
        (st, serde_json::from_slice(&raw).unwrap_or(Value::Null))
    }

    pub(crate) fn get(&self, target: &str) -> (u16, Value) {
        self.call("GET", target, json!({}))
    }

    pub(crate) fn post(&self, target: &str, body: Value) -> (u16, Value) {
        self.call("POST", target, body)
    }

    pub(crate) fn delete(&self, target: &str) -> (u16, Value) {
        self.call("DELETE", target, json!({}))
    }

    pub(crate) fn summary(&self, file: &str) -> (u16, Value) {
        self.get(&format!("/api/summary?file={file}"))
    }

    pub(crate) fn rev(&self, file: &str) -> String {
        self.summary(file).1["source_rev"]
            .as_str()
            .unwrap_or("")
            .to_string()
    }

    pub(crate) fn wait_idle(&self, timeout: Duration) -> bool {
        let started = Instant::now();
        while started.elapsed() < timeout {
            if self
                .get("/api/status")
                .1
                .get("summarizing")
                .and_then(Value::as_bool)
                == Some(false)
            {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    pub(crate) fn wait_state(&self, file: &str, expected: &str, timeout: Duration) -> Value {
        let started = Instant::now();
        loop {
            let (_, v) = self.summary(file);
            if v.get("state").and_then(Value::as_str) == Some(expected) {
                return v;
            }
            if started.elapsed() > timeout {
                panic!("state для {file} не стал {expected}: {v}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub(crate) fn generate_wait(&self, file: &str, body: Value, wait_sec: u64) -> Value {
        let (st, v) = self.post("/api/summary/generate", body);
        assert_eq!(st, 202, "generate {file}: {v}");
        assert!(
            self.wait_idle(Duration::from_secs(wait_sec)),
            "timeout {file}"
        );
        self.wait_state(file, "fresh", Duration::from_secs(10))
    }

    pub(crate) fn write_transcript(&self, stem: &str, texts: &[&str]) -> String {
        let utterances: Vec<Value> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| {
                json!({
                    "start": i as f64 * 2.0,
                    "end": i as f64 * 2.0 + 1.8,
                    "speaker": if i % 2 == 0 { "Спикер 1" } else { "Спикер 2" },
                    "text": text,
                })
            })
            .collect();
        let data = json!({
            "meta": {"speakers": ["Спикер 1", "Спикер 2"], "speakers_info": []},
            "utterances": utterances,
        });
        std::fs::write(
            self.rec.join(format!("{stem}.transcript.json")),
            serde_json::to_vec_pretty(&data).unwrap(),
        )
        .unwrap();
        let wav = format!("{stem}.wav");
        self.rev(&wav)
    }

    pub(crate) fn artifact(&self, stem: &str) -> Value {
        serde_json::from_slice(
            &std::fs::read(self.rec.join(format!("{stem}.summary.json"))).unwrap(),
        )
        .unwrap()
    }
}

pub(crate) fn open_sse(port: u16) -> TcpStream {
    let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    s.write_all(
        b"GET /api/transcribe_stream HTTP/1.0\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .unwrap();
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if s.read(&mut byte).unwrap_or(0) == 0 {
            panic!("SSE закрылся до заголовков");
        }
        head.push(byte[0]);
    }
    s
}

pub(crate) fn read_sse_until_terminal(s: &mut TcpStream, limit: Duration) -> String {
    let started = Instant::now();
    let mut out = String::new();
    let mut buf = [0u8; 4096];
    while started.elapsed() < limit {
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                out.push_str(&String::from_utf8_lossy(&buf[..n]));
                if out.contains("summary-error") || out.contains("summary-done") {
                    break;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(_) => break,
        }
    }
    out
}

fn parse_sse_events(raw: &str) -> Vec<(String, Value)> {
    let mut events = Vec::new();
    let mut current_event = String::new();
    for line in raw.lines() {
        if let Some(ev) = line.strip_prefix("event: ") {
            current_event = ev.trim().to_string();
        } else if let Some(data) = line.strip_prefix("data: ") {
            if let Ok(v) = serde_json::from_str::<Value>(data) {
                events.push((std::mem::take(&mut current_event), v));
            }
        }
    }
    events
}

pub(crate) fn assert_qa_contract(c: &Contract, file: &str) {
    let (st, v) = c.post("/api/qa/ask", json!({"file": file, "question": "   "}));
    assert_eq!((st, v["code"].as_str()), (400, Some("empty_question")));

    let body = serde_json::to_vec(&json!({
        "file": file,
        "question": "Какие шаги согласовали?",
        "history": [],
    }))
    .unwrap();
    let (st, headers, raw) = http(
        c.port,
        "POST",
        "/api/qa/ask",
        &[("Content-Type", "application/json")],
        &body,
    );
    assert_eq!(st, 200);
    assert!(headers
        .iter()
        .any(|(k, v)| k == "content-type" && v.contains("text/event-stream")));
    let events = parse_sse_events(&String::from_utf8_lossy(&raw));
    assert!(events.iter().any(|(ev, v)| ev == "meta"
        && v["mode"] == "full"
        && v["turns_considered"].as_u64() >= Some(2)));
    assert!(events.iter().any(|(ev, _)| ev == "stage"));
    assert!(events.iter().any(|(ev, _)| ev == "delta"));
    let done = events
        .iter()
        .find(|(ev, _)| ev == "done")
        .map(|(_, v)| v)
        .expect("нет события done");
    let done_text = done["text"].as_str().unwrap_or("");
    assert!(!done_text.is_empty());
    assert!(!done_text.contains("[#") && !done_text.contains("Опорные реплики"));
    assert_eq!(done["citations"], json!([0, 1]));

    let (st, v) = c.post("/api/qa/cancel", json!({}));
    assert_eq!((st, v["cancelled"].as_bool()), (200, Some(false)));

    let qa_gate = c.base.join("gate-qa-cancel");
    let _ = std::fs::remove_file(&qa_gate);
    std::env::set_var("MR_SUMMARY_FAKE_GATE", &qa_gate);
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "gate");
    let port = c.port;
    let ask_body = serde_json::to_vec(&json!({
        "file": file,
        "question": "Проверка отмены диалога",
        "history": [],
    }))
    .unwrap();
    let handle = std::thread::spawn(move || {
        http(
            port,
            "POST",
            "/api/qa/ask",
            &[("Content-Type", "application/json")],
            &ask_body,
        )
    });
    let started = Instant::now();
    let mut cancelled = false;
    while started.elapsed() < Duration::from_secs(5) {
        let (st, v) = c.post("/api/qa/cancel", json!({}));
        assert_eq!(st, 200);
        if v["cancelled"].as_bool() == Some(true) {
            cancelled = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(cancelled, "qa cancel не сработал");
    let (st, _, raw) = handle.join().unwrap();
    assert_eq!(st, 200);
    let cancel_events = parse_sse_events(&String::from_utf8_lossy(&raw));
    assert!(cancel_events
        .iter()
        .any(|(ev, v)| ev == "error" && v["code"] == "cancelled"));

    let busy_gate = c.base.join("gate-qa-busy");
    let _ = std::fs::remove_file(&busy_gate);
    std::env::set_var("MR_SUMMARY_FAKE_GATE", &busy_gate);
    let (st, _) = c.post(
        "/api/summary/generate",
        json!({"file": file, "preset_id": "meeting", "detail": "normal", "source_rev": c.rev(file), "force": true}),
    );
    assert_eq!(st, 202);
    let (st, v) = c.post(
        "/api/qa/ask",
        json!({"file": file, "question": "Проверка занятости итогов"}),
    );
    assert_eq!((st, v["code"].as_str()), (409, Some("busy_summary")));
    std::fs::write(&busy_gate, b"1").unwrap();
    assert!(c.wait_idle(Duration::from_secs(20)));
    std::env::remove_var("MR_SUMMARY_FAKE_GATE");
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "1");
}

pub(crate) fn assert_kb_contract(c: &Contract) {
    c.write_transcript(
        "kb-alpha",
        &[
            "Согласовали переход на новый индексный слой и хранилище.",
            "Решили проверить нагрузку на кластер к пятнице.",
        ],
    );
    let (st, v) = c.post("/api/kb/reindex", json!({}));
    assert_eq!(st, 200);
    assert!(v["indexed_meetings"].as_u64().unwrap_or(0) >= 1);
    assert!(v["total_chunks"].as_u64().unwrap_or(0) >= 1);

    let (st, v) = c.get("/api/kb/status");
    assert_eq!(st, 200);
    assert_eq!(
        (
            v["vectors_ready"].as_bool(),
            v["embedder_ready"].as_bool(),
            v["indexing"].as_bool()
        ),
        (Some(true), Some(true), Some(false))
    );
    assert!(v["indexed_meetings"].as_u64().unwrap_or(0) >= 1);
    assert!(v["total_meetings"].as_u64().unwrap_or(0) >= 1);
    assert!(v["vector_chunks"].as_u64().unwrap_or(0) >= 1);

    // Пунктуация в запросе не должна ломать FTS5; проверяем bm25, vector и hybrid (RRF).
    let (st, v) = c.post(
        "/api/kb/search",
        json!({"query": "кластер?! (хранилище)", "strategy": "bm25", "speaker": "Спикер 1", "limit": 5}),
    );
    assert_eq!(st, 200);
    assert_eq!(v["strategy_used"].as_str(), Some("bm25"));
    let results = v["results"].as_array().unwrap();
    assert!(!results.is_empty());
    assert!(results.iter().any(|r| r["title"] == "kb-alpha"));
    assert!(results[0]["bm25_score"].as_f64().unwrap_or(0.0) > 0.0);
    assert!(results[0]["vector_score"].is_null());

    let (st, v) = c.post(
        "/api/kb/search",
        json!({"query": "нагрузка на кластер хранилище", "strategy": "vector", "speaker": "Спикер 1", "limit": 5}),
    );
    assert_eq!(st, 200);
    assert_eq!(
        (v["strategy_used"].as_str(), v["vectors_ready"].as_bool()),
        (Some("vector"), Some(true))
    );
    let vec_results = v["results"].as_array().unwrap();
    assert!(!vec_results.is_empty());
    assert!(vec_results[0]["vector_score"].as_f64().unwrap_or(0.0) > 0.0);
    assert_eq!(vec_results[0]["bm25_score"].as_f64(), Some(0.0));

    let (st, v) = c.post(
        "/api/kb/search",
        json!({"query": "нагрузка на кластер хранилище", "strategy": "hybrid", "speaker": "Спикер 1", "limit": 5}),
    );
    assert_eq!(st, 200);
    assert_eq!(v["strategy_used"].as_str(), Some("hybrid"));
    let hyb_results = v["results"].as_array().unwrap();
    let alpha = hyb_results
        .iter()
        .find(|r| r["title"] == "kb-alpha")
        .expect("kb-alpha не найден в hybrid");
    assert!(alpha["bm25_score"].as_f64().unwrap_or(0.0) > 0.0);
    assert!(alpha["vector_score"].as_f64().unwrap_or(0.0) > 0.0);

    let (st, v) = c.post("/api/kb/ask", json!({"query": "   ", "strategy": "hybrid"}));
    assert_eq!((st, v["code"].as_str()), (400, Some("empty_question")));

    let body = serde_json::to_vec(&json!({
        "query": "Что решили про нагрузку на кластер?",
        "strategy": "hybrid",
        "limit": 4,
    }))
    .unwrap();
    let (st, headers, raw) = http(
        c.port,
        "POST",
        "/api/kb/ask",
        &[("Content-Type", "application/json")],
        &body,
    );
    assert_eq!(st, 200);
    assert!(headers
        .iter()
        .any(|(k, v)| k == "content-type" && v.contains("text/event-stream")));
    let events = parse_sse_events(&String::from_utf8_lossy(&raw));
    assert!(events.iter().any(|(ev, _)| ev == "stage"));
    assert!(events.iter().any(|(ev, v)| ev == "meta"
        && v["strategy_used"] == "hybrid"
        && v["vectors_ready"] == true
        && !v["chunks"].as_array().unwrap().is_empty()));
    assert!(events.iter().any(|(ev, _)| ev == "delta"));
    let done = events
        .iter()
        .find(|(ev, _)| ev == "done")
        .map(|(_, v)| v)
        .expect("нет события done в /api/kb/ask");
    let text = done["text"].as_str().unwrap_or("");
    assert!(!text.is_empty() && !text.contains("[#") && !text.contains("Опорные реплики"));
    assert_eq!(done["cited_chunks"], json!([1]));

    let (st, v) = c.post("/api/kb/cancel", json!({}));
    assert_eq!((st, v["cancelled"].as_bool()), (200, Some(false)));
}
