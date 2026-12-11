use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const CANARY: &str = "CANARY_0123456789abcdef0123456789abcdef";

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn http(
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

struct Contract {
    port: u16,
    base: PathBuf,
    rec: PathBuf,
}

impl Drop for Contract {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

impl Contract {
    fn new() -> Self {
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

    fn get(&self, target: &str) -> (u16, Value) {
        self.call("GET", target, json!({}))
    }

    fn post(&self, target: &str, body: Value) -> (u16, Value) {
        self.call("POST", target, body)
    }

    fn delete(&self, target: &str) -> (u16, Value) {
        self.call("DELETE", target, json!({}))
    }

    fn summary(&self, file: &str) -> (u16, Value) {
        self.get(&format!("/api/summary?file={file}"))
    }

    fn rev(&self, file: &str) -> String {
        self.summary(file).1["source_rev"]
            .as_str()
            .unwrap_or("")
            .to_string()
    }

    fn wait_idle(&self, timeout: Duration) -> bool {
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

    fn wait_state(&self, file: &str, expected: &str, timeout: Duration) -> Value {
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

    fn generate_wait(&self, file: &str, body: Value, wait_sec: u64) -> Value {
        let (st, v) = self.post("/api/summary/generate", body);
        assert_eq!(st, 202, "generate {file}: {v}");
        assert!(
            self.wait_idle(Duration::from_secs(wait_sec)),
            "timeout {file}"
        );
        self.wait_state(file, "fresh", Duration::from_secs(10))
    }

    fn write_transcript(&self, stem: &str, texts: &[&str]) -> String {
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

    fn artifact(&self, stem: &str) -> Value {
        serde_json::from_slice(
            &std::fs::read(self.rec.join(format!("{stem}.summary.json"))).unwrap(),
        )
        .unwrap()
    }
}

fn open_sse(port: u16) -> TcpStream {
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

fn read_sse_until_terminal(s: &mut TcpStream, limit: Duration) -> String {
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

/// Один последовательный сценарий: env-переменные общие на процесс, поэтому
/// второй тест в этом бинарнике делить их с ним нельзя.
#[test]
fn summary_contract_suite() {
    let c = Contract::new();

    // Синтетический транскрипт: canary нужен только для проверки SSE-утечек.
    let texts = [
        format!("{CANARY} Обсудили срок запуска и договорились проверить отчёт до среды."),
        "Решили подготовить план и отправить его коллегам завтра.".to_string(),
        "Вопрос по бюджету остался открытым.".to_string(),
        "Согласовали дату следующей встречи и ответственного за задачи.".to_string(),
    ];
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    let rev = c.write_transcript("contract-sample", &refs);
    let md_before = "# Синтетическая расшифровка\n\n- реплики\n";
    std::fs::write(c.rec.join("contract-sample.md"), md_before).unwrap();
    let wav = c.base.join("src.wav");
    mr_audio::write_stereo_wav(&wav, &vec![0.1; 1600], &vec![0.1; 1600], 16000).unwrap();
    let (st, _, raw) = http(
        c.port,
        "POST",
        "/api/upload",
        &[("X-Filename", "contract-sample.wav")],
        &std::fs::read(&wav).unwrap(),
    );
    assert_eq!(st, 200, "upload: {raw:?}");
    let file = "contract-sample.wav";

    let (st, v) = c.get("/api/summary/presets");
    assert_eq!((st, v["catalog_version"].as_u64()), (200, Some(2)));
    let presets = v["presets"].as_array().unwrap();
    assert_eq!(
        (
            presets.len(),
            presets[6]["id"].as_str(),
            presets[7]["id"].as_str(),
            presets[7]["kind"].as_str()
        ),
        (10, Some("universal"), Some("spin"), Some("methodology"))
    );

    let (st, v) = c.summary(file);
    assert_eq!((st, v["state"].as_str()), (200, Some("missing")));
    assert_eq!(rev.len(), 64);
    assert!(v["classification"].is_object());
    assert_eq!(
        (
            v["settings"]["auto_suggest"].as_bool(),
            v["settings"]["gpu"].as_str(),
            v["capabilities"]["classifier"].as_str()
        ),
        (Some(true), Some("auto"), Some("heuristic"))
    );
    assert!(matches!(
        v["model"]["context_tokens"].as_u64(),
        Some(16_384 | 32_768)
    ));
    assert_eq!(
        v["limits"]["min_free_ram_mb"],
        v["model"]["required_free_mb"]
    );
    assert!(v["limits"]["min_free_ram_mb"].as_u64().unwrap() >= 6_656);

    let (st, v) = c.get("/api/summary/gpu");
    assert_eq!((st, v["installing"].as_bool()), (200, Some(false)));
    assert!(v["supported"].is_boolean());

    let (st, v) = c.post(
        "/api/summary/classify",
        json!({"file": file, "force": true}),
    );
    assert_eq!(
        (st, v["source_rev"].as_str(), v["cache_hit"].as_bool()),
        (200, Some(rev.as_str()), Some(false))
    );
    assert!(v["classification"]["spec_version"].is_string());

    for (body, exp_st, exp_code) in [
        (
            json!({"file": file, "preset_id": "meeting", "detail": "normal", "source_rev": "0".repeat(64)}),
            409,
            "stale_source",
        ),
        (
            json!({"file": file, "preset_id": "meeting", "detail": "normal"}),
            400,
            "source_rev_required",
        ),
        (
            json!({"file": file, "preset_id": "nope", "detail": "normal", "source_rev": rev}),
            400,
            "invalid_preset",
        ),
        (
            json!({"file": file, "preset_id": "meeting", "detail": "huge", "source_rev": rev}),
            400,
            "invalid_detail",
        ),
    ] {
        let (st, v) = c.post("/api/summary/generate", body);
        assert_eq!((st, v["code"].as_str()), (exp_st, Some(exp_code)));
    }

    let (st, v) = c.post(
        "/api/summary/generate",
        json!({"file": file, "preset_id": "meeting", "detail": "normal", "source_rev": rev}),
    );
    assert_eq!(st, 202, "generate: {v}");
    let first_job = v["job_id"].as_str().unwrap().to_string();
    // Контракт: идентификатор job — UUID, по нему приходят SSE-события и cancel.
    assert!(
        first_job.len() == 36
            && first_job
                .chars()
                .all(|ch| ch.is_ascii_hexdigit() || ch == '-')
    );
    assert!(c.wait_idle(Duration::from_secs(20)));
    let v = c.wait_state(file, "fresh", Duration::from_secs(10));
    let summary_id = v["summary"]["id"].as_str().unwrap().to_string();
    assert!(
        !summary_id.is_empty()
            && !v["summary"]["sections"].as_array().unwrap().is_empty()
            && !v["summary"]["markdown"].as_str().unwrap().is_empty()
    );
    assert_eq!(v["summary"]["job_id"], summary_id);
    let json_path = c.rec.join("contract-sample.summary.json");
    let md_path = c.rec.join("contract-sample.summary.md");
    assert!(json_path.is_file() && md_path.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [&json_path, &md_path] {
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
    assert_eq!(
        std::fs::read_to_string(c.rec.join("contract-sample.md")).unwrap(),
        md_before
    );

    let (st, v) = c.post(
        "/api/summary/generate",
        json!({"file": file, "preset_id": "meeting", "detail": "normal", "source_rev": rev}),
    );
    assert_eq!(
        (st, v["cached"].as_bool(), v["summary_id"].as_str()),
        (200, Some(true), Some(summary_id.as_str()))
    );
    let v = c.generate_wait(file, json!({"file": file, "preset_id": "meeting", "detail": "normal", "source_rev": rev, "force": true}), 20);
    assert_ne!(v["summary"]["id"].as_str(), Some(summary_id.as_str()));

    let item = c.get("/api/recordings").1["recordings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == file)
        .expect("записи нет")
        .clone();
    assert_eq!(
        (
            item["has_summary"].as_bool(),
            item["has_transcript"].as_bool()
        ),
        (Some(true), Some(true))
    );

    let (st, v) = c.post(
        "/api/recordings/rename",
        json!({"path": item["path"], "name": "contract-renamed"}),
    );
    assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
    let renamed = "contract-renamed.wav";
    assert!(
        c.rec.join("contract-renamed.summary.json").is_file()
            && c.rec.join("contract-renamed.summary.md").is_file()
            && !json_path.exists()
    );
    let (st, v) = c.summary(renamed);
    assert_eq!((st, v["state"].as_str()), (200, Some("fresh")));
    // Абсолютный путь идёт через тот же резолвер: относительный ключ не меняется.
    let abs = c.rec.join(renamed);
    let (st, v) = c.summary(&abs.to_string_lossy());
    assert_eq!((st, v["state"].as_str()), (200, Some("fresh")));
    assert!(v["summary"].is_object());

    #[cfg(unix)]
    {
        let outside = c.base.join("outside.wav");
        std::fs::write(&outside, b"not-audio").unwrap();
        let link = c.rec.join("evil.wav");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let (st, v) = c.post("/api/summary/generate", json!({"file": "evil.wav", "preset_id": "meeting", "detail": "normal", "source_rev": c.rev(renamed), "force": true}));
        assert_eq!((st, v["code"].as_str()), (404, Some("outside_save_dir")));
    }

    let (st, v) = c.post(
        "/api/transcript/edit",
        json!({"file": renamed, "old_speaker": "Спикер 2", "speaker": "Участник"}),
    );
    assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
    assert!(v["rev"].is_string());
    assert_eq!(c.summary(renamed).1["state"], "stale");

    let big = vec![b'{'; 70 * 1024];
    let (st, _, raw) = http(
        c.port,
        "POST",
        "/api/summary/classify",
        &[("Content-Type", "application/json")],
        &big,
    );
    assert_eq!(
        (
            st,
            serde_json::from_slice::<Value>(&raw).unwrap()["code"].as_str()
        ),
        (413, Some("body_too_large"))
    );

    // Удалённые маршруты — 404, а не новые эндпоинты под старыми именами.
    for (method, path) in [
        ("GET", "/api/summary/status"),
        ("GET", "/api/summary_stream"),
        ("POST", "/api/summary/edit"),
    ] {
        assert_eq!(
            http(c.port, method, path, &[], b"{}").0,
            404,
            "{method} {path}"
        );
    }

    // manual_only — операторский откат: рекомендации нет.
    std::env::set_var("SUMMARY_CLASSIFIER_MODE", "manual_only");
    assert!(c.summary(renamed).1["classification"].is_null());
    let (st, v) = c.post("/api/summary/classify", json!({"file": renamed}));
    assert_eq!(
        (st, v["code"].as_str()),
        (409, Some("classifier_manual_only"))
    );
    let (st, v) = c.post("/api/summary/settings", json!({"auto_suggest": true}));
    assert_eq!(
        (st, v["code"].as_str()),
        (409, Some("classifier_manual_only"))
    );
    std::env::remove_var("SUMMARY_CLASSIFIER_MODE");

    assert_eq!(
        c.post("/api/summary/settings", json!({"auto_suggest": false}))
            .0,
        200
    );
    assert!(c.summary(renamed).1["classification"].is_null());
    let (st, v) = c.post("/api/summary/settings", json!({"gpu": "cuda"}));
    assert_eq!((st, v["code"].as_str()), (400, Some("invalid_gpu_mode")));
    assert_eq!(
        c.post("/api/summary/settings", json!({"auto_suggest": true}))
            .0,
        200
    );

    // Этап и терминал идут одной SSE-шиной, без текста в ответе POST.
    let mut sse = open_sse(c.port);
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "slow");
    let (st, v) = c.post("/api/summary/generate", json!({"file": renamed, "preset_id": "meeting", "detail": "normal", "source_rev": c.rev(renamed), "force": true}));
    assert_eq!(st, 202);
    let active_job = v["job_id"].as_str().unwrap().to_string();
    let (st, v) = c.post("/api/summary/generate", json!({"file": renamed, "preset_id": "meeting", "detail": "normal", "source_rev": c.rev(renamed), "force": true}));
    assert_eq!((st, v["code"].as_str()), (409, Some("summary_busy")));
    std::thread::sleep(Duration::from_millis(300));
    let (st, v) = c.post("/api/summary/cancel", json!({"job_id": active_job}));
    assert_eq!((st, v["cancelled"].as_bool()), (200, Some(true)));
    let capture = read_sse_until_terminal(&mut sse, Duration::from_secs(8));
    assert!(
        capture.contains("summary-stage")
            && capture.contains("summary-error")
            && capture.contains("cancelled"),
        "{capture}"
    );
    assert!(!capture.contains(CANARY), "canary утёк в SSE");
    for line in capture.lines().filter(|l| l.starts_with("data: ")) {
        let event: Value = serde_json::from_str(&line[6..]).unwrap();
        if event["type"].as_str().unwrap_or("").starts_with("summary-") {
            for forbidden in ["text", "delta", "token", "markdown", "prompt", "message"] {
                assert!(
                    event.get(forbidden).is_none(),
                    "запрещённое поле {forbidden}: {event}"
                );
            }
        }
    }
    let pcts: Vec<u64> = capture
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.strip_prefix("data: ")?).ok())
        .filter(|e| e["type"] == "summary-stage")
        .filter_map(|e| e["pct"].as_u64())
        .collect();
    assert!(
        pcts.windows(2).all(|w| w[0] <= w[1]),
        "pct не монотонен: {pcts:?}"
    );
    assert!(c.wait_idle(Duration::from_secs(5)));

    // Две одновременные заявки — ровно один 202 и один 409.
    let concurrent_gate = c.base.join("gate-concurrent");
    std::env::set_var("MR_SUMMARY_FAKE_GATE", &concurrent_gate);
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "gate");
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let rev_concurrent = c.rev(renamed);
    let port = c.port;
    let mut statuses: Vec<u16> = (0..2)
        .map(|_| {
            let barrier = barrier.clone();
            let rev = rev_concurrent.clone();
            std::thread::spawn(move || {
                barrier.wait();
                let bytes = serde_json::to_vec(&json!({"file": renamed, "preset_id": "meeting", "detail": "normal", "source_rev": rev, "force": true})).unwrap();
                http(port, "POST", "/api/summary/generate", &[("Content-Type", "application/json")], &bytes).0
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|h| h.join().unwrap())
        .collect();
    statuses.sort_unstable();
    assert_eq!(statuses, vec![202, 409]);
    std::fs::write(&concurrent_gate, b"1").unwrap();
    assert!(c.wait_idle(Duration::from_secs(20)));
    std::env::remove_var("MR_SUMMARY_FAKE_GATE");
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "1");

    mr_app_lib::set_transcribing_for_test(true);
    let (st, v) = c.post("/api/summary/generate", json!({"file": renamed, "preset_id": "meeting", "detail": "normal", "source_rev": c.rev(renamed), "force": true}));
    assert_eq!(
        (st, v["code"].as_str()),
        (409, Some("transcription_running"))
    );
    mr_app_lib::set_transcribing_for_test(false);

    let (st, v) = c.post(
        "/api/summary/cancel",
        json!({"job_id": "00000000-0000-4000-8000-000000000000"}),
    );
    assert_eq!((st, v["code"].as_str()), (404, Some("unknown_job")));

    let before_id = c.summary(renamed).1["summary"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut sse = open_sse(c.port);
    let stale_gate = c.base.join("gate-stale");
    let _ = std::fs::remove_file(&stale_gate);
    std::env::set_var("MR_SUMMARY_FAKE_GATE", &stale_gate);
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "gate");
    assert_eq!(c.post("/api/summary/generate", json!({"file": renamed, "preset_id": "meeting", "detail": "normal", "source_rev": c.rev(renamed), "force": true})).0, 202);
    assert_eq!(c.post("/api/transcript/edit", json!({"file": renamed, "index": 0, "text": "Изменённая реплика для проверки устаревания."})).0, 200);
    std::fs::write(&stale_gate, b"1").unwrap();
    let capture = read_sse_until_terminal(&mut sse, Duration::from_secs(8));
    assert!(capture.contains("stale_source"), "{capture}");
    assert!(c.wait_idle(Duration::from_secs(5)));
    let after = c.summary(renamed).1;
    assert_eq!(
        (after["state"].as_str(), after["summary"]["id"].as_str()),
        (Some("stale"), Some(before_id.as_str()))
    );
    std::env::remove_var("MR_SUMMARY_FAKE_GATE");
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "1");

    // Headless проверяет runtime раньше модели: оба кода означают отсутствие компонента.
    std::env::remove_var("MR_SUMMARY_FAKE_BACKEND");
    let (st, v) = c.post("/api/summary/generate", json!({"file": renamed, "preset_id": "meeting", "detail": "normal", "source_rev": c.rev(renamed), "force": true}));
    assert_eq!(st, 503);
    assert!(matches!(
        v["code"].as_str(),
        Some("model_missing" | "runtime_missing")
    ));
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "1");

    let json_path = c.rec.join("contract-renamed.summary.json");
    let v2 = std::fs::read_to_string(&json_path)
        .unwrap()
        .replace("podtekst.summary/v1", "podtekst.summary/v2");
    std::fs::write(&json_path, v2).unwrap();
    assert_eq!(c.summary(renamed).1["state"], "unsupported");
    let rev_now = c.rev(renamed);
    assert_eq!((c.post("/api/summary/generate", json!({"file": renamed, "preset_id": "meeting", "detail": "normal", "source_rev": rev_now, "force": true})).1["code"].as_str()), Some("schema_unsupported"));
    assert_eq!((c.post("/api/summary/generate", json!({"file": renamed, "preset_id": "meeting", "detail": "normal", "source_rev": rev_now, "allow_downgrade": true})).1["code"].as_str()), Some("schema_unsupported"));
    assert!(std::fs::read_to_string(&json_path)
        .unwrap()
        .contains("podtekst.summary/v2"));
    c.generate_wait(renamed, json!({"file": renamed, "preset_id": "meeting", "detail": "normal", "source_rev": rev_now, "force": true, "allow_downgrade": true}), 20);
    let backups = std::fs::read_dir(&c.rec)
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .contains(".summary.json.newer.")
        })
        .count();
    assert_eq!(backups, 1);

    // v2 появился между preflight и commit — без force+allow_downgrade файл не трогаем.
    let race_gate = c.base.join("gate-race");
    let _ = std::fs::remove_file(&race_gate);
    std::env::set_var("MR_SUMMARY_FAKE_GATE", &race_gate);
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "gate");
    let mut sse = open_sse(c.port);
    assert_eq!(c.post("/api/summary/generate", json!({"file": renamed, "preset_id": "meeting", "detail": "normal", "source_rev": c.rev(renamed), "force": true})).0, 202);
    let v2_during = std::fs::read_to_string(&json_path)
        .unwrap()
        .replace("podtekst.summary/v1", "podtekst.summary/v2");
    std::fs::write(&json_path, &v2_during).unwrap();
    std::fs::write(&race_gate, b"1").unwrap();
    assert!(
        read_sse_until_terminal(&mut sse, Duration::from_secs(20)).contains("schema_unsupported")
    );
    assert_eq!(std::fs::read_to_string(&json_path).unwrap(), v2_during);
    std::env::remove_var("MR_SUMMARY_FAKE_GATE");
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "1");
    assert!(c.wait_idle(Duration::from_secs(5)));
    c.generate_wait(renamed, json!({"file": renamed, "preset_id": "meeting", "detail": "normal", "source_rev": c.rev(renamed), "force": true, "allow_downgrade": true}), 20);

    // Summary не входит в core: отдельный блок system.
    let models = &c.get("/api/system").1["system"]["models"];
    let summary_item = models["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["kind"] == "summary")
        .expect("summary нет");
    assert_eq!(
        (
            summary_item["ram_mb"].as_u64(),
            summary_item["required_free_mb"].as_u64()
        ),
        (Some(7168), Some(8192))
    );
    assert!(models["core_total"].as_u64().unwrap() >= 1);
    assert!(!models["missing_core"]
        .as_array()
        .unwrap()
        .iter()
        .any(|id| id.as_str().unwrap_or("").contains("sum-")));
    assert_eq!(models["summary"]["supported"], true);
    let status = c.get("/api/status").1;
    assert_eq!(
        (
            status["features"]["summary"].as_bool(),
            status["summary_classifier"].as_str(),
            status["summarizing"].as_bool()
        ),
        (Some(true), Some("heuristic"), Some(false))
    );

    std::env::set_var("MR_FAKE_CAPTURE", "1");
    let (st, v) = c.post("/api/record/start", json!({"mode": "mix"}));
    assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
    let started_file = v["file"].as_str().unwrap().to_string();
    let (st, v) = c.post("/api/summary/generate", json!({"file": renamed, "preset_id": "meeting", "detail": "normal", "source_rev": c.rev(renamed), "force": true}));
    assert_eq!((st, v["code"].as_str()), (409, Some("recording_active")));
    std::thread::sleep(Duration::from_millis(50));
    let (st, v) = c.post("/api/record/stop", json!({}));
    assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
    std::env::remove_var("MR_FAKE_CAPTURE");
    let recorded = v["file"].as_str().unwrap_or(&started_file).to_string();
    let stem = Path::new(&recorded)
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let rev_recorded = c.write_transcript(
        &stem,
        &[
            "Проверка удаления итогов вместе с записью.",
            "Обсудили срок и задачи на следующей неделе.",
        ],
    );
    std::fs::write(c.rec.join(format!("{stem}.md")), "# t\n").unwrap();
    c.generate_wait(&Path::new(&recorded).file_name().unwrap().to_string_lossy(), json!({"file": recorded, "preset_id": "meeting", "detail": "normal", "source_rev": rev_recorded}), 20);
    let (rjson, rmd) = (
        c.rec.join(format!("{stem}.summary.json")),
        c.rec.join(format!("{stem}.summary.md")),
    );
    assert!(rjson.is_file() && rmd.is_file());
    assert_eq!(
        c.post("/api/recordings/delete", json!({"path": recorded}))
            .0,
        200
    );
    assert!(!rjson.exists() && !rmd.exists() && !Path::new(&recorded).exists());

    std::fs::write(&json_path, "{broken").unwrap();
    assert_eq!(c.summary(renamed).1["state"], "corrupt");
    c.generate_wait(renamed, json!({"file": renamed, "preset_id": "meeting", "detail": "normal", "source_rev": c.rev(renamed), "force": true}), 20);
    let corrupt = std::fs::read_dir(&c.rec)
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .contains(".summary.json.corrupt.")
        })
        .count();
    assert_eq!(corrupt, 1);

    std::fs::write(
        c.rec.join("short.transcript.json"),
        serde_json::to_vec(&json!({"utterances": []})).unwrap(),
    )
    .unwrap();
    assert_eq!(
        (c.post("/api/summary/classify", json!({"file": "short.wav"}))
            .1["code"]
            .as_str()),
        Some("no_text")
    );
    c.write_transcript("tiny", &["Привет."]);
    assert_eq!(
        (c.post("/api/summary/classify", json!({"file": "tiny.wav"}))
            .1["code"]
            .as_str()),
        Some("too_short")
    );

    let legal_rev = c.write_transcript("legal", &refs);
    assert_eq!((c.post("/api/summary/generate", json!({"file": "legal.wav", "preset_id": "legal", "detail": "normal", "source_rev": legal_rev})).1["code"].as_str()), Some("confirmation_required"));
    c.generate_wait("legal.wav", json!({"file": "legal.wav", "preset_id": "legal", "detail": "short", "source_rev": legal_rev, "confirm_sensitive": true}), 20);
    let artifact = c.artifact("legal");
    assert_eq!(
        (
            artifact["preset"]["confirmed_sensitive"].as_bool(),
            artifact["preset"]["id"].as_str()
        ),
        (Some(true), Some("legal"))
    );

    let pad = "детали ".repeat(65);
    let long: Vec<String> = (0..650)
        .map(|i| {
            format!("Обсудили пункт {i}: решили подготовить отчёт и проверить срок до среды. {pad}")
        })
        .collect();
    let long_refs: Vec<&str> = long.iter().map(String::as_str).collect();
    let long_rev = c.write_transcript("long", &long_refs);
    let mut sse = open_sse(c.port);
    c.generate_wait("long.wav", json!({"file": "long.wav", "preset_id": "meeting", "detail": "normal", "source_rev": long_rev}), 30);
    assert!(read_sse_until_terminal(&mut sse, Duration::from_secs(5)).contains("summary-done"));
    let artifact = c.artifact("long");
    assert_eq!(
        (
            artifact["provenance"]["mode"].as_str(),
            artifact["provenance"]["reduce_levels"].as_u64()
        ),
        (Some("map_reduce"), Some(1))
    );
    assert!(
        artifact["provenance"]["chunks"].as_u64().unwrap() >= 2
            && !artifact["summary"]["sections"]
                .as_array()
                .unwrap()
                .is_empty()
    );

    // Невалидный reduce не теряет job — отдаём заземлённый merge частичных ответов.
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "reduce_invalid");
    c.generate_wait("long.wav", json!({"file": "long.wav", "preset_id": "meeting", "detail": "normal", "source_rev": long_rev, "force": true}), 30);
    let artifact = c.artifact("long");
    assert_eq!(
        (
            artifact["provenance"]["mode"].as_str(),
            artifact["provenance"]["retry_reason"].as_str()
        ),
        (Some("map_reduce"), Some("reduce_invalid"))
    );
    assert!(artifact["provenance"]["parser_recovered"].as_u64().unwrap() >= 1);
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "1");

    let thin_texts: Vec<String> = (0..20)
        .map(|i| format!("Обсудили пункт номер {i} и проверили отчёт по запуску проекта."))
        .collect();
    let thin_refs: Vec<&str> = thin_texts.iter().map(String::as_str).collect();
    let thin_rev = c.write_transcript("thin", &thin_refs);
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "thin_once");
    c.generate_wait("thin.wav", json!({"file": "thin.wav", "preset_id": "meeting", "detail": "normal", "source_rev": thin_rev}), 20);
    let artifact = c.artifact("thin");
    assert!(artifact["provenance"]["parser_retries"].as_u64().unwrap() >= 1);
    assert!(artifact["provenance"]["retry_reason"]
        .as_str()
        .unwrap_or("")
        .contains("output_thin"));
    assert!(artifact["summary"]["items_total"].as_u64().unwrap() >= 2);
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "1");

    let decision_rev = c.write_transcript(
        "decision",
        &[
            "Решили перенести запуск на следующую неделю.",
            "Подготовить отчёт поручили коллегам.",
            "Вопрос по бюджету остался открытым.",
        ],
    );
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "no_decisions");
    c.generate_wait("decision.wav", json!({"file": "decision.wav", "preset_id": "meeting", "detail": "normal", "source_rev": decision_rev}), 20);
    let artifact = c.artifact("decision");
    assert!(artifact["summary"]["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .all(|w| w != "fallback_extracted"));
    assert!(artifact["summary"]["sections"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == "decisions" && !s["items"].as_array().unwrap().is_empty()));
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "1");

    // Пользовательские шаблоны: неизменяемость встроенных, CRUD, инвалидация кэша и default_preset.
    assert_eq!(c.post("/api/summary/templates", json!({"id": "meeting", "label": "Попытка подмены", "sections": [{"title": "Тезисы", "role": "plain"}]})).1["code"], "builtin_immutable");
    assert_eq!(
        c.delete("/api/summary/templates?id=spin").1["code"],
        "builtin_immutable"
    );
    let (st, v) = c.post("/api/summary/templates", json!({
        "label": "Тестовый протокол",
        "domain": "Проверка пользовательских шаблонов.",
        "protocol_mode": "strict",
        "ignore_chatter": true,
        "hide_empty": true,
        "sections": [
            {"id": "facts", "title": "Позиции сторон", "hint": "отдельно по каждому", "role": "plain"},
            {"id": "steps", "title": "Поручения суда", "hint": "с датами", "role": "task"}
        ]
    }));
    assert_eq!(
        (
            st,
            v["preset"]["kind"].as_str(),
            v["preset"]["editable"].as_bool(),
            v["preset"]["protocol_mode"].as_str(),
            v["presets"].as_array().map(Vec::len)
        ),
        (200, Some("custom"), Some(true), Some("strict"), Some(11))
    );
    let custom_id = v["preset"]["id"].as_str().unwrap().to_string();
    let pv1 = v["preset"]["prompt_version"].as_str().unwrap().to_string();

    let sum_view = c.generate_wait("decision.wav", json!({"file": "decision.wav", "preset_id": custom_id, "detail": "normal", "source_rev": decision_rev}), 20);
    assert_eq!(sum_view["summary"]["preset_id"], custom_id);
    assert!(sum_view["summary"]["sections"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == "facts"));
    let (st, v) = c.post("/api/summary/generate", json!({"file": "decision.wav", "preset_id": custom_id, "detail": "normal", "source_rev": decision_rev}));
    assert_eq!((st, v["cached"].as_bool()), (200, Some(true)));

    // Правка раздела меняет prompt_version и сбрасывает кэш без force.
    let (st, v) = c.post("/api/summary/templates", json!({
        "id": custom_id,
        "label": "Тестовый протокол",
        "domain": "Проверка пользовательских шаблонов.",
        "protocol_mode": "strict",
        "sections": [
            {"id": "facts", "title": "Доводы и факты", "hint": "цифры дословно", "role": "plain"},
            {"id": "steps", "title": "Поручения суда", "hint": "с датами", "role": "task"}
        ]
    }));
    assert_eq!(st, 200);
    assert_ne!(pv1, v["preset"]["prompt_version"].as_str().unwrap());
    c.generate_wait("decision.wav", json!({"file": "decision.wav", "preset_id": custom_id, "detail": "normal", "source_rev": decision_rev}), 20);

    assert_eq!(
        c.post(
            "/api/summary/settings",
            json!({"default_preset": custom_id})
        )
        .0,
        200
    );
    let (st, v) = c.get("/api/summary/templates");
    assert_eq!((st, v["code"].as_str()), (405, Some("method_not_allowed")));
    let (st, v) = c.delete(&format!("/api/summary/templates?id=%20{custom_id}%20"));
    assert_eq!((st, v["presets"].as_array().map(Vec::len)), (200, Some(10)));
    assert!(c.get("/api/summary/settings").1["settings"]["default_preset"].is_null());

    assert_qa_contract(&c, renamed);
    assert_kb_contract(&c);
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

fn assert_qa_contract(c: &Contract, file: &str) {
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

fn assert_kb_contract(c: &Contract) {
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
