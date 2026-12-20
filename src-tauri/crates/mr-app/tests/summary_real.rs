use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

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
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut last_err = String::new();
    for _ in 0..200 {
        match TcpStream::connect(format!("127.0.0.1:{port}")) {
            Ok(mut s) => {
                let _ = s.set_read_timeout(Some(Duration::from_secs(120)));
                let req = format!(
                    "{method} {target} HTTP/1.0\r\nHost: 127.0.0.1\r\nConnection: close\r\n\
                     Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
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

fn json_call(port: u16, method: &str, target: &str, body: Value) -> (u16, Value) {
    let bytes = serde_json::to_vec(&body).unwrap();
    let (status, _, raw) = http(port, method, target, &bytes);
    (status, serde_json::from_slice(&raw).unwrap_or(Value::Null))
}

fn wait_until<F: FnMut() -> bool>(limit: Duration, mut f: F) -> bool {
    let started = Instant::now();
    while started.elapsed() < limit {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

/// SHA-256 модели итогов из `mr-models/models-manifest.json` — того же
/// источника, по которому качает `.github/scripts/fetch_summary_model.sh`.
fn manifest_summary_sha256() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../mr-models/models-manifest.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let manifest: Value = serde_json::from_str(&text).expect("models-manifest.json: JSON");
    manifest["models"]
        .as_array()
        .and_then(|models| {
            models
                .iter()
                .find(|model| model["kind"] == "summary")
                .and_then(|model| model["files"][0]["sha256"].as_str())
        })
        .expect("в манифесте нет модели итогов")
        .to_string()
}

fn vm_hwm_mb(pid: u32) -> Option<u64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let line = text.lines().find(|l| l.starts_with("VmHWM:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
}

/// Ищет установленный GPU-пакет в пользовательском каталоге данных: тест
/// работает с изолированным `MEETING_RECORDER_DATA_DIR` и без override
/// sidecar уходил на CPU.
fn installed_gpu_pack() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("MR_SUMMARY_GPU_DIR").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let mut candidates = Vec::new();
    for key in ["PODTEKST_DATA_DIR", "MEETING_RECORDER_DATA_DIR"] {
        if let Some(value) = std::env::var_os(key).filter(|value| !value.is_empty()) {
            candidates.push(PathBuf::from(value));
        }
    }
    #[cfg(target_os = "windows")]
    if let Some(appdata) = std::env::var_os("APPDATA") {
        candidates.push(PathBuf::from(appdata).join("Podtekst"));
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Podtekst"),
        );
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join(".local").join("share"))
            });
        if let Some(base) = base {
            candidates.push(base.join("podtekst"));
        }
    }
    for data in candidates {
        let Ok(entries) = std::fs::read_dir(data.join("runtime").join("gpu")) else {
            continue;
        };
        for entry in entries.flatten() {
            let pack = entry.path();
            if pack.join("state.json").is_file()
                && (pack.join("libggml-vulkan.so").is_file()
                    || pack.join("ggml-vulkan.dll").is_file())
            {
                return Some(pack);
            }
        }
    }
    None
}

fn timeout_secs() -> u64 {
    std::env::var("SUMMARY_REAL_TIMEOUT")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|&value| value > 0)
        .unwrap_or(900)
}

struct Cleanup {
    base: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        mr_app_lib::shutdown_summary_for_test();
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

// Без env тест печатает причину и проходит; SUMMARY_REQUIRE_REAL=1
// делает пропуск ошибкой.
#[test]
fn summary_real_smoke() {
    let runtime = std::env::var("MR_SUMMARY_RUNTIME").ok();
    let model = std::env::var("MR_SUMMARY_MODEL").ok();
    let transcript = std::env::var("MR_TEST_TRANSCRIPT").ok();
    let require = std::env::var("SUMMARY_REQUIRE_REAL").ok().as_deref() == Some("1");
    let (Some(runtime), Some(model), Some(transcript)) = (runtime, model, transcript) else {
        let reason = "нужны MR_SUMMARY_RUNTIME, MR_SUMMARY_MODEL, MR_TEST_TRANSCRIPT";
        if require {
            panic!("SUMMARY_REQUIRE_REAL=1, но {reason}");
        }
        eprintln!("summary_real: skip — {reason}");
        return;
    };
    if !PathBuf::from(&runtime).exists() {
        panic!("runtime не найден: {runtime}");
    }
    if !PathBuf::from(&model).is_file() {
        panic!("модель не найдена: {model}");
    }
    let source = PathBuf::from(&transcript);
    if !source.is_file() {
        panic!("транскрипт не найден: {transcript}");
    }
    let base = std::env::temp_dir().join(format!(
        "mr-summary-real-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let rec = base.join("rec");
    std::fs::create_dir_all(&rec).unwrap();
    let config = json!({"save_dir": rec.to_string_lossy(), "auto_transcribe": false});
    std::fs::write(
        base.join("config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    let file = "real-sample.wav";
    let transcript_bytes = std::fs::copy(&source, rec.join("real-sample.transcript.json"))
        .map_err(|e| panic!("копирование транскрипта: {e}"))
        .unwrap();
    std::fs::write(rec.join("real-sample.md"), "# synthetic\n").unwrap();
    assert!(transcript_bytes > 0);

    let installed_gpu = installed_gpu_pack();
    std::env::remove_var("PODTEKST_DATA_DIR");
    std::env::set_var("MEETING_RECORDER_DATA_DIR", &base);
    std::env::set_var("PODTEKST_SUMMARY_ENABLED", "1");
    std::env::set_var("MR_SUMMARY_RUNTIME", &runtime);
    std::env::set_var("MR_SUMMARY_MODEL", &model);
    if let Some(gpu) = installed_gpu {
        std::env::set_var("MR_SUMMARY_GPU_DIR", gpu);
    }
    std::env::remove_var("MR_SUMMARY_FAKE_BACKEND");

    let port = free_port();
    let _cleanup = Cleanup { base: base.clone() };
    mr_app_lib::spawn_test_http_server(port);
    let (st, v) = json_call(port, "GET", &format!("/api/summary?file={file}"), json!({}));
    assert_eq!(st, 200, "GET: {v}");
    let rev = v["source_rev"].as_str().unwrap().to_string();
    assert_eq!(
        v["capabilities"]["runtime"], "sidecar",
        "runtime не найден: {v}"
    );
    assert_eq!(v["block_reason"], Value::Null, "preflight блокирует: {v}");
    let peak_budget_mb = v["limits"]["estimate_peak_mb"].as_u64().unwrap_or(14_500) + 2048;

    let started = Instant::now();
    let (st, v) = json_call(
        port,
        "POST",
        "/api/summary/generate",
        json!({"file": file, "preset_id": "meeting", "detail": "normal", "source_rev": rev}),
    );
    assert_eq!(st, 202, "generate: {v}");
    let job = v["job_id"].as_str().unwrap().to_string();
    let timeout = Duration::from_secs(timeout_secs());
    let done = wait_until(timeout, || {
        let (_, s) = json_call(port, "GET", "/api/status", json!({}));
        s["summarizing"].as_bool() == Some(false)
    });
    assert!(done, "генерация не завершилась за {} с", timeout.as_secs());
    let elapsed = started.elapsed();
    let (st, v) = json_call(port, "GET", &format!("/api/summary?file={file}"), json!({}));
    assert_eq!(st, 200);
    assert_eq!(v["state"], "fresh", "нет fresh-артефакта: {v}");
    let summary = &v["summary"];
    assert!(summary["id"].is_string());
    assert!(!summary["sections"].as_array().unwrap().is_empty());
    assert!(!summary["markdown"].as_str().unwrap().is_empty());
    assert_eq!(summary["source_rev"], rev);
    let json_path = rec.join("real-sample.summary.json");
    let artifact: Value = serde_json::from_slice(&std::fs::read(&json_path).unwrap()).unwrap();
    assert_eq!(artifact["source"]["rev"], rev);
    // Ожидаемый хеш берём из манифеста моделей, а не литералом: при плановом
    // обновлении модели проверка не должна требовать правки теста (P1).
    assert_eq!(
        artifact["generator"]["model_sha256"],
        manifest_summary_sha256().as_str()
    );
    assert!(artifact["generator"]["prompt_version"]
        .as_str()
        .unwrap()
        .starts_with("meeting-"));
    let pid_file = base.join("summary/sidecar.pid.json");
    let peak = std::fs::read_to_string(&pid_file)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|r| r["pid"].as_u64())
        .and_then(|pid| vm_hwm_mb(pid as u32));
    let duration_ms = artifact["generator"]["duration_ms"].as_u64().unwrap_or(0);
    let timings = &artifact["generator"]["timings_ms"];
    println!(
        "summary_real: runtime={} threads={} ctx={} mode={} total={}ms wall={}ms timings={} peak_hwm_mb={:?} items={}",
        artifact["generator"]["runtime"],
        artifact["generator"]["threads"],
        artifact["generator"]["context"],
        artifact["provenance"]["mode"],
        duration_ms,
        elapsed.as_millis(),
        timings,
        peak,
        artifact["summary"]["items_total"]
    );
    if let Some(peak) = peak {
        assert!(
            peak <= peak_budget_mb,
            "пик {peak} MiB выше бюджета {peak_budget_mb} MiB"
        );
    }

    // Cancel <= 2 c: артефакт предыдущего job остаётся целым.
    let (st, v) = json_call(
        port,
        "POST",
        "/api/summary/generate",
        json!({"file": file, "preset_id": "meeting", "detail": "normal",
               "source_rev": rev, "force": true}),
    );
    assert_eq!(st, 202, "cancel generate: {v}");
    let job2 = v["job_id"].as_str().unwrap().to_string();
    std::thread::sleep(Duration::from_millis(500));
    let cancel_started = Instant::now();
    let (st, v) = json_call(port, "POST", "/api/summary/cancel", json!({"job_id": job2}));
    assert_eq!(
        (st, v["cancelled"].as_bool()),
        (200, Some(true)),
        "cancel: {v}"
    );
    let stopped = wait_until(Duration::from_secs(5), || {
        let (_, s) = json_call(port, "GET", "/api/status", json!({}));
        s["summarizing"].as_bool() == Some(false)
    });
    let cancel_ms = cancel_started.elapsed().as_millis();
    assert!(stopped, "cancel не остановил job");
    assert!(cancel_ms <= 2000, "cancel {cancel_ms} ms > 2 c");
    let (_, v) = json_call(port, "GET", &format!("/api/summary?file={file}"), json!({}));
    assert_eq!(v["state"], "fresh", "cancel испортил прежний артефакт");
    println!("summary_real: cancel={cancel_ms}ms job={job}");
}
