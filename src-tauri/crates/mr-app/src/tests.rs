use crate::cli::{Cli, CtcMode};
use crate::http;
use crate::recording;
use clap::Parser;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

/// Сериализует тесты, которым нужны переменные окружения или глобальное
/// состояние процесса (`summary::is_active`, очередь расшифровки, флаги записи).
pub(crate) static TEST_ENV_LOCK: Mutex<()> = Mutex::new(());

pub(crate) struct TempDataDir {
    dir: PathBuf,
    prev_env: Vec<(&'static str, Option<OsString>)>,
    _lock: MutexGuard<'static, ()>,
}

impl TempDataDir {
    pub(crate) fn new(tag: &str) -> Self {
        let lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("mr-{tag}-{}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut this = Self {
            dir,
            prev_env: Vec::new(),
            _lock: lock,
        };
        let path = this.dir.clone();
        this.set_var("MEETING_RECORDER_DATA_DIR", &path);
        this
    }

    pub(crate) fn path(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn set_var(&mut self, key: &'static str, val: impl AsRef<std::ffi::OsStr>) {
        if !self.prev_env.iter().any(|(k, _)| *k == key) {
            self.prev_env.push((key, std::env::var_os(key)));
        }
        std::env::set_var(key, val);
    }

    pub(crate) fn remove_var(&mut self, key: &'static str) {
        if !self.prev_env.iter().any(|(k, _)| *k == key) {
            self.prev_env.push((key, std::env::var_os(key)));
        }
        std::env::remove_var(key);
    }

    pub(crate) fn with_save_dir(self, subdir: &str) -> (Self, PathBuf) {
        let save = if subdir.is_empty() {
            self.dir.clone()
        } else {
            self.dir.join(subdir)
        };
        std::fs::create_dir_all(&save).unwrap();
        std::fs::write(
            self.dir.join("config.json"),
            serde_json::to_vec(&json!({"save_dir": save})).unwrap(),
        )
        .unwrap();
        (self, save)
    }
}

impl Drop for TempDataDir {
    fn drop(&mut self) {
        for (key, prev) in self.prev_env.drain(..).rev() {
            match prev {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

// Имя `tests` сохраняет прежние пути и имена тестов после выноса из `lib.rs`.
#[allow(clippy::module_inception)]
mod tests {
    use super::*;
    use recording::{recording_name, RecordingState};

    #[test]
    fn cli_validates_speaker_bounds_and_ctc_options() {
        for args in [
            vec![
                "podtekst",
                "--transcribe",
                "a.wav",
                "--min-speakers",
                "2",
                "--max-speakers",
                "2",
            ],
            vec![
                "podtekst",
                "--transcribe",
                "a.wav",
                "--min-speakers",
                "2",
                "--max-speakers",
                "5",
            ],
            vec!["podtekst", "--transcribe", "a.wav", "--min-speakers", "3"],
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            assert!(cli.validate_speakers().is_ok());
        }
        let bad = Cli::try_parse_from([
            "podtekst",
            "--transcribe",
            "a.wav",
            "--min-speakers",
            "5",
            "--max-speakers",
            "2",
        ])
        .unwrap();
        let err = bad.validate_speakers().unwrap_err();
        assert!(
            err.contains("--min-speakers") && err.contains("--max-speakers"),
            "{err}"
        );

        assert!(CtcMode::Auto.allows(true) && !CtcMode::Auto.allows(false));
        assert!(!CtcMode::Off.allows(true) && CtcMode::On.allows(false));

        let opts_off = Cli::try_parse_from([
            "podtekst",
            "--transcribe",
            "a.wav",
            "--engine",
            "gigaam",
            "--language",
            "RU",
            "--ctc",
            "off",
        ])
        .unwrap()
        .transcribe_options();
        assert!(!opts_off.ctc_enabled);
        assert_eq!(
            (opts_off.engine.as_str(), opts_off.language.as_str()),
            ("gigaam", "ru")
        );

        let opts_on = Cli::try_parse_from(["podtekst", "--transcribe", "a.wav", "--ctc", "on"])
            .unwrap()
            .transcribe_options();
        assert!(opts_on.ctc_enabled);
    }

    #[test]
    fn recording_name_has_interval_and_date() {
        let start = 1_700_000_000u64;
        let name = recording_name(start, Some(start + 65));
        let started = recording_name(start, None);
        assert!(
            !name.starts_with('[') && !name.contains(']') && name.ends_with(".wav"),
            "{name}"
        );
        assert!(
            name.contains("__") && started.contains("__"),
            "нет разделителя даты"
        );
        assert!(
            name.len() > started.len(),
            "после остановки нет времени окончания: {name}"
        );
        if !cfg!(windows) {
            assert_eq!(
                started.matches(':').count(),
                1,
                "в стартовом имени только ЧЧ:ММ: {started}"
            );
        }
    }

    #[test]
    fn recording_start_stop_roundtrip() {
        let (mut env, _) = TempDataDir::new("app").with_save_dir("Recordings");
        env.set_var("MR_FAKE_CAPTURE", "1");
        let mut st = RecordingState::default();
        let r = recording::start_recording_inner(&mut st, "split", false);
        assert_eq!(r["ok"].as_bool(), Some(true));
        assert!(st.is_recording);
        let s = recording::stop_recording_inner(&mut st, false);
        assert_eq!(s["ok"].as_bool(), Some(true));
        assert!(!st.is_recording);
    }
}

mod live_api_tests {
    use super::*;
    use http::{run_http_server, static_body};

    struct TestServer {
        env: TempDataDir,
        save_dir: PathBuf,
        port: u16,
    }

    impl TestServer {
        fn start(tag: &str, save_subdir: &str) -> Self {
            let (env, save_dir) = TempDataDir::new(tag).with_save_dir(save_subdir);
            let port = TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let state = Arc::new(Mutex::new(recording::RecordingState::default()));
            std::thread::spawn(move || run_http_server(state, port));
            let srv = Self {
                env,
                save_dir,
                port,
            };
            assert_eq!(srv.get("/api/status").0, 200);
            srv
        }

        fn raw(
            &self,
            method: &str,
            target: &str,
            headers: &[(&str, &str)],
            body: &[u8],
        ) -> (u16, Vec<(String, String)>, Vec<u8>) {
            let mut last_err = String::new();
            for _ in 0..100 {
                match TcpStream::connect(format!("127.0.0.1:{}", self.port)) {
                    Ok(mut s) => {
                        let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                        let mut req = format!("{method} {target} HTTP/1.0\r\n");
                        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
                            req.push_str("Host: 127.0.0.1\r\n");
                        }
                        req.push_str("Connection: close\r\n");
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
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
            }
            panic!("сервер не поднялся на порту {}: {last_err}", self.port);
        }

        fn json(
            &self,
            method: &str,
            target: &str,
            headers: &[(&str, &str)],
            body: &[u8],
        ) -> (u16, Value) {
            let (st, _, raw) = self.raw(method, target, headers, body);
            (
                st,
                serde_json::from_slice(&raw).expect("тело должно быть JSON"),
            )
        }

        fn get(&self, target: &str) -> (u16, Value) {
            self.json("GET", target, &[], &[])
        }

        fn delete(&self, target: &str) -> (u16, Value) {
            self.json("DELETE", target, &[], &[])
        }

        fn post(&self, target: &str, body: Value) -> (u16, Value) {
            let bytes = serde_json::to_vec(&body).unwrap();
            self.json(
                "POST",
                target,
                &[("Content-Type", "application/json")],
                &bytes,
            )
        }
    }

    #[test]
    fn static_fallback_outside_repo() {
        struct CwdRestore(PathBuf);
        impl Drop for CwdRestore {
            fn drop(&mut self) {
                let _ = std::env::set_current_dir(&self.0);
            }
        }
        // Запуск не из корня репо обязан отдавать вшитую статику, а не 404.
        let _guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _cwd = CwdRestore(std::env::current_dir().unwrap());
        std::env::set_current_dir(std::env::temp_dir()).unwrap();
        for (path, prefix, needle) in [
            ("index.html", "text/html", Some(r#"id="app""#)),
            ("css/app.css", "text/css", Some("--bg-canvas")),
            (
                "js/app.js",
                "application/javascript",
                Some("transcript-reload"),
            ),
            ("favicon.svg", "image/svg+xml", Some("<svg")),
            ("icon.png", "image/png", None),
        ] {
            let (kind, body) = static_body(path).unwrap_or_else(|| panic!("fallback {path}"));
            assert!(kind.starts_with(prefix), "{path}: {kind}");
            if let Some(needle) = needle {
                assert!(String::from_utf8_lossy(&body).contains(needle), "{path}");
            } else {
                assert!(!body.is_empty());
            }
        }
        assert!(static_body("nope.txt").is_none());
        assert!(static_body("../main.rs").is_none());
    }

    #[test]
    fn restored_endpoints_roundtrip() {
        let srv = TestServer::start("live", "rec");
        let rec = &srv.save_dir;

        // Статика нового UI: Svelte-бандл с тем же контрактом (маркеры в бандле).
        let (st, _, body) = srv.raw("GET", "/", &[], &[]);
        assert_eq!(st, 200);
        assert!(
            String::from_utf8_lossy(&body).contains(r#"id="app""#),
            "index.html не Svelte-шелл"
        );
        let (st, _, css) = srv.raw("GET", "/css/app.css", &[], &[]);
        assert_eq!(st, 200);
        assert!(String::from_utf8_lossy(&css).contains("--bg-canvas"));
        let (st, _, js_bytes) = srv.raw("GET", "/js/app.js", &[], &[]);
        assert_eq!(st, 200);
        let js = String::from_utf8_lossy(&js_bytes);
        // Ищем классы, которые реально попадают в собранный бандл: у picker это `summary-picker`.
        for marker in [
            "transcript-grid",
            "summary-block",
            "summary-picker",
            "summary-result",
            "packsListSettings",
        ] {
            assert!(js.contains(marker), "нет маркера {marker}");
        }

        // Настоящий WAV через mr-audio + имя с кириллицей и пробелом.
        let wav_src = rec.join("src.wav");
        mr_audio::write_stereo_wav(&wav_src, &vec![0.1; 16000], &vec![0.1; 16000], 16000).unwrap();
        let wav_bytes = std::fs::read(&wav_src).unwrap();
        let fname_enc = "%D1%82%D0%B5%D1%81%D1%82%20%D0%B7%D0%B2%D1%83%D0%BA.wav";
        let (st, v) = srv.json(
            "POST",
            "/api/upload",
            &[("X-Filename", fname_enc), ("Content-Type", "audio/wav")],
            &wav_bytes,
        );
        assert_eq!((st, v["ok"].as_bool()), (200, Some(true)), "upload: {v}");
        let saved_name = "тест звук.wav";
        assert!(rec.join(saved_name).exists(), "файл не сохранён на диск");

        let (st, v) = srv.get(&format!("/api/transcript/metrics?file={fname_enc}"));
        assert_eq!(st, 404);
        assert!(v.get("error").is_some());

        let transcript = json!({
            "schema": 1,
            "meta": {
                "audio": saved_name,
                "speakers_info": [
                    {"id": "spk-A", "name": "Спикер A", "matched_name": "Я"},
                    {"id": "spk-B", "name": "Собеседник", "matched_name": null}
                ]
            },
            "utterances": [
                {"start": 0.0, "end": 0.5, "speaker": "Спикер A", "channel": 0, "text": "раз два"},
                {"start": 0.6, "end": 1.0, "speaker": "Собеседник", "channel": 1, "text": "да"}
            ]
        });
        std::fs::write(
            rec.join("тест звук.transcript.json"),
            serde_json::to_vec(&transcript).unwrap(),
        )
        .unwrap();
        let (st, v) = srv.get(&format!("/api/transcript/metrics?file={fname_enc}"));
        assert_eq!(st, 200, "метрики не посчитались: {v}");
        assert_eq!(v["schema"], 1);
        assert!(v.get("totals").is_some());
        let speakers = v["speakers"].as_array().unwrap();
        assert_eq!(speakers.len(), 2);
        assert!(speakers.iter().any(|s| s["name"] == "Я"));
        let share: f64 = speakers.iter().filter_map(|s| s["share"].as_f64()).sum();
        assert!((share - 1.0).abs() < 0.01, "доли не сходятся: {share}");
        assert_eq!(srv.delete("/api/metrics/baseline").0, 200);

        let (st, v) = srv.get("/api/recordings");
        assert_eq!(st, 200);
        let item = v["recordings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["name"] == saved_name)
            .expect("записи нет в списке")
            .clone();
        assert_eq!(item["date"].as_str().map(str::len), Some(19));
        assert_eq!(item["has_transcript"], false);
        assert_eq!(item["has_summary"], false);
        assert!(item["duration_sec"].as_f64().unwrap_or(0.0) > 0.5);

        // Раздача медиа + HEAD + Range (нужно для сниппетов `#t=` и WebKitGTK/GStreamer).
        let audio_target = format!("/audio/{fname_enc}");
        let (st, hs, body) = srv.raw("GET", &audio_target, &[], &[]);
        assert_eq!(st, 200);
        assert!(hs
            .iter()
            .any(|(k, v)| k == "content-type" && v.starts_with("audio/")));
        assert_eq!(body.len(), wav_bytes.len());
        assert!(hs
            .iter()
            .any(|(k, v)| k == "content-length" && v == &wav_bytes.len().to_string()));
        assert!(!hs
            .iter()
            .any(|(k, v)| k == "transfer-encoding" && v.contains("chunked")));

        let (st, hs, head_body) = srv.raw("HEAD", &audio_target, &[], &[]);
        assert_eq!(st, 200);
        assert!(head_body.is_empty());
        assert!(hs.iter().any(|(k, v)| k == "accept-ranges" && v == "bytes"));
        assert!(hs
            .iter()
            .any(|(k, v)| k == "content-length" && v == &wav_bytes.len().to_string()));

        let (st, hs, part) = srv.raw("GET", &audio_target, &[("Range", "bytes=0-9")], &[]);
        assert_eq!((st, part.len()), (206, 10));
        assert!(hs
            .iter()
            .any(|(k, v)| k == "content-range" && v.starts_with("bytes 0-9/")));

        let (st, hs, tail) = srv.raw("GET", &audio_target, &[("Range", "bytes=-10")], &[]);
        assert_eq!((st, tail.len()), (206, 10));
        assert!(hs.iter().any(|(k, v)| {
            k == "content-range"
                && v == &format!(
                    "bytes {}-{}/{}",
                    wav_bytes.len() - 10,
                    wav_bytes.len() - 1,
                    wav_bytes.len()
                )
        }));

        let (st, hs, _) = srv.raw("GET", &audio_target, &[("Range", "bytes=999999-")], &[]);
        assert_eq!(st, 416);
        assert!(hs
            .iter()
            .any(|(k, v)| k == "content-range" && v == &format!("bytes */{}", wav_bytes.len())));
        assert_eq!(srv.raw("GET", "/audio/nope.mp3", &[], &[]).0, 404);

        // Фрагмент спикера из stereo WAV обязан быть моно без эха второго канала.
        let (st, hs, wav) = srv.raw(
            "GET",
            &format!("/api/media/snippet?file={fname_enc}&start=0&end=1&channel=0"),
            &[],
            &[],
        );
        assert_eq!(st, 200);
        assert!(hs
            .iter()
            .any(|(k, v)| k == "content-type" && v == "audio/wav"));
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1);

        let (st, v) = srv.post(
            "/api/recordings/rename",
            json!({"path": item["path"], "name": "Совещание с командой"}),
        );
        assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
        assert!(rec.join("Совещание с командой.wav").exists() && !rec.join(saved_name).exists());

        assert_eq!(srv.post("/api/record/mode", json!({"mode": "mix"})).0, 200);
        let (_, v) = srv.get("/api/record/mode");
        assert_eq!(
            (v["mode"].as_str(), v["explicit"].as_bool()),
            (Some("mix"), Some(true))
        );

        let (st, v) = srv.get("/api/record/auto_detect");
        assert_eq!(
            (st, v["ok"].as_bool(), v["mode"].as_str()),
            (200, Some(true), Some("off"))
        );
        assert!(v["supported"].is_boolean() && v["capability"].is_string());
        assert_eq!(
            srv.post("/api/record/auto_detect", json!({"mode": "invalid"}))
                .0,
            400
        );
        let (st, v) = srv.post("/api/record/auto_detect", json!({"mode": "notify"}));
        assert_eq!(
            (st, v["ok"].as_bool(), v["mode"].as_str()),
            (200, Some(true), Some("notify"))
        );
        assert_eq!(
            srv.post("/api/record/auto_detect/dismiss", json!({})).0,
            200
        );
        let (_, v) = srv.get("/api/status");
        assert_eq!(v["auto_detect"]["mode"], "notify");
        assert_eq!(v["auto_detect"]["auto_recording"], false);
        assert!(v["auto_detect"]["prompt"].is_null());
        assert_eq!(
            srv.post("/api/record/auto_detect", json!({"mode": "off"}))
                .0,
            200
        );

        assert_eq!(srv.get("/api/transcribe/auto").1["enabled"], true);
        assert_eq!(
            srv.post("/api/transcribe/auto", json!({"enabled": false}))
                .0,
            200
        );
        assert_eq!(srv.get("/api/transcribe/auto").1["enabled"], false);

        let (_, v) = srv.get("/api/status");
        assert_eq!(v["transcribing"], false);
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
        assert!(v["arch"].is_string() && v["self_update"].is_boolean());
        assert_eq!(
            (
                v["features"]["summary"].as_bool(),
                v["summarizing"].as_bool()
            ),
            (Some(true), Some(false))
        );
        assert!(v["summary_supported"].is_boolean());

        // Summary: каталог и базовые коды ошибок живут без модели и runtime.
        let (st, v) = srv.get("/api/summary/presets");
        assert_eq!((st, v["presets"].as_array().map(Vec::len)), (200, Some(10)));
        let (st, v) = srv.get("/api/summary/settings");
        assert_eq!(
            (st, v["capabilities"]["classifier"].as_str()),
            (200, Some("heuristic"))
        );
        let (st, v) = srv.get("/api/summary");
        assert_eq!((st, v["code"].as_str()), (400, Some("no_file")));
        let (st, v) = srv.get("/api/summary?file=nope.wav");
        assert_eq!((st, v["code"].as_str()), (404, Some("no_transcript")));
        for (method, path) in [
            ("GET", "/api/summary/status"),
            ("GET", "/api/summary_stream"),
            ("POST", "/api/summary/edit"),
        ] {
            assert_eq!(srv.raw(method, path, &[], b"{}").0, 404, "{method} {path}");
        }
        let too_big = vec![b'{'; 65 * 1024 + 1];
        let (st, v) = srv.json(
            "POST",
            "/api/summary/classify",
            &[("Content-Type", "application/json")],
            &too_big,
        );
        assert_eq!((st, v["code"].as_str()), (413, Some("body_too_large")));

        let (st, v) = srv.get("/api/transcribe/queue");
        assert_eq!((st, v["running"].as_bool()), (200, Some(false)));
        assert!(v["queue"].is_array());
        assert_eq!(
            srv.post("/api/transcribe/queue/remove", json!({"file": "nope.wav"}))
                .1["ok"],
            false
        );
        let (st, v) = srv.json(
            "POST",
            "/api/transcribe/queue/clear",
            &[("Content-Type", "application/json")],
            &[],
        );
        assert_eq!(
            (st, v["ok"].as_bool(), v["cleared"].as_u64()),
            (200, Some(true), Some(0))
        );

        let (st, v) = srv.get("/api/hotwords");
        assert_eq!(
            (
                st,
                v["limit"].as_u64(),
                v["presets"].as_array().map(Vec::len)
            ),
            (200, Some(500), Some(4))
        );
        assert_eq!(v["active_presets"].as_array().map(Vec::len), Some(0));
        let (st, v) = srv.post(
            "/api/hotwords",
            json!({"hotwords": ["докер => Docker"], "active_presets": ["it", "unknown"]}),
        );
        assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
        assert_eq!(
            (&v["active_presets"], &v["hotwords"]),
            (&json!(["it"]), &json!(["докер => Docker"]))
        );

        assert_eq!(
            srv.get("/api/system")
                .1
                .pointer("/system/version")
                .and_then(Value::as_str),
            Some(env!("CARGO_PKG_VERSION"))
        );
        let (st, v) = srv.post(
            "/api/system/check",
            json!({"probe_audio": false, "include_optional": false}),
        );
        assert_eq!(
            (st, v["ok"].as_bool(), v["checks"].as_array().map(Vec::len)),
            (200, Some(true), Some(10))
        );
        assert!(srv.get("/api/journal").1["sessions"].is_array());
        assert!(srv.get("/api/crashes").1["items"].is_array());
        assert_eq!(
            srv.get("/api/update/state").1["current"],
            env!("CARGO_PKG_VERSION")
        );

        // Защита от CSRF и DNS rebinding: чужой Origin или Host отбиваются 403.
        assert_eq!(
            srv.raw(
                "GET",
                "/api/status",
                &[("Origin", "https://evil.example")],
                &[]
            )
            .0,
            403
        );
        assert_eq!(
            srv.raw("GET", "/api/status", &[("Host", "evil.example:8765")], &[])
                .0,
            403
        );
        let origin = format!("http://127.0.0.1:{}", srv.port);
        assert_eq!(
            srv.raw("GET", "/api/status", &[("Origin", &origin)], &[]).0,
            200
        );

        assert_eq!(
            srv.post(
                "/api/people/add_external",
                json!({"name": "Тестовый Гость", "role": "Клиент"})
            )
            .0,
            200
        );
        assert!(srv.get("/api/people").1["people"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "Тестовый Гость"));
        assert_eq!(
            srv.post(
                "/api/people/update",
                json!({"old_name": "Тестовый Гость", "name": "Гость Обновлён", "role": "Партнёр"})
            )
            .0,
            200
        );
        assert_eq!(
            srv.get("/api/people").1["people"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["name"] == "Гость Обновлён")
                .and_then(|p| p["role"].as_str()),
            Some("Партнёр")
        );
        assert_eq!(
            srv.post("/api/people/remove", json!({"name": "Гость Обновлён"}))
                .0,
            200
        );
        assert!(!srv.get("/api/people").1["people"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "Гость Обновлён"));

        let emb: Vec<f64> = (0..mr_ml::EMBEDDING_DIM)
            .map(|i| i as f64 / mr_ml::EMBEDDING_DIM as f64)
            .collect();
        let (st, v) = srv.post(
            "/api/voiceprints/save",
            json!({"name": "Тестовый Голос", "embedding": emb, "audio_file": "", "old_name": ""}),
        );
        assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
        // Сохранение обязано писать и центроид, и прототип.
        let vp: Value = serde_json::from_str(
            &std::fs::read_to_string(srv.env.path().join("packs/default/voiceprints.json"))
                .unwrap(),
        )
        .unwrap();
        let prof = vp["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "Тестовый Голос")
            .expect("профиль не сохранён");
        assert_eq!(
            prof["embedding"].as_array().unwrap().len(),
            mr_ml::EMBEDDING_DIM
        );
        assert_eq!(prof["prototypes"].as_array().unwrap().len(), 1);
        assert!(srv.get("/api/voiceprints").1["voiceprints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "Тестовый Голос"));
        let people_res = srv.get("/api/people").1;
        assert!(people_res["voiceprints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n == "Тестовый Голос"));
        assert!(people_res["people"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "Тестовый Голос"));

        // После удаления голоса открытая расшифровка не остаётся «узнанной».
        let transcript = rec.join("Совещание с командой.transcript.json");
        std::fs::write(
            &transcript,
            serde_json::to_vec(&json!({
                "meta": {"speakers_info": [{"name": "Тестовый Голос", "matched": true, "matched_name": "Тестовый Голос"}]},
                "utterances": []
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            srv.post("/api/voiceprints/delete", json!({"name": "Тестовый Голос", "audio_file": rec.join("Совещание с командой.wav")})).0,
            200
        );
        let cleared: Value =
            serde_json::from_str(&std::fs::read_to_string(&transcript).unwrap()).unwrap();
        assert_eq!(cleared["meta"]["speakers_info"][0]["matched"], false);

        // Импорт пакета JSON-бандлом + деталка + поштучное удаление образца.
        let emb1: Vec<Value> = (0..mr_ml::EMBEDDING_DIM)
            .map(|i| json!((i as f64 + 1.0) / mr_ml::EMBEDDING_DIM as f64))
            .collect();
        let emb2: Vec<Value> = (0..mr_ml::EMBEDDING_DIM)
            .map(|i| json!(1.0 - i as f64 / mr_ml::EMBEDDING_DIM as f64))
            .collect();
        let bundle = json!({
            "format": "meeting-recorder-voicepack-v2",
            "manifest": {"id": "test-pack", "name": "Тестовый Пакет"},
            "people": [{"name": "TestVoice1"}],
            "voiceprints": {"version": 3, "profiles": [{
                "name": "TestVoice1", "embedding": emb1, "samples_count": 2, "updated_at": "",
                "prototypes": [
                    {"id": "p1", "embedding": emb1, "duration_sec": 1.0, "quality": 1.0, "created_at": "2026-01-01T00:00:00Z", "snippet_relpath": null},
                    {"id": "p2", "embedding": emb2, "duration_sec": 2.0, "quality": 1.0, "created_at": "2026-01-02T00:00:00Z", "snippet_relpath": null},
                ],
            }]},
        });
        let (st, v) = srv.json(
            "POST",
            "/api/voicepacks/import",
            &[
                ("Content-Type", "application/octet-stream"),
                ("X-Filename", "test.voicepack.json"),
            ],
            &serde_json::to_vec(&bundle).unwrap(),
        );
        assert_eq!((st, v["ok"].as_bool()), (200, Some(true)), "import: {v}");
        let (_, det) = srv.get("/api/voiceprints/detail?name=TestVoice1");
        assert_eq!(
            (
                det["ok"].as_bool(),
                det["prototypes"].as_array().map(Vec::len)
            ),
            (Some(true), Some(2))
        );
        assert!(
            det["consistency"]["status"].is_string()
                && det["prototypes"][0].get("suspect").is_some()
        );
        assert_eq!(
            srv.post(
                "/api/voiceprints/delete_sample",
                json!({"name": "TestVoice1", "prototype_id": "p1"})
            )
            .0,
            200
        );
        let protos = srv.get("/api/voiceprints/detail?name=TestVoice1").1["prototypes"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!((protos.len(), protos[0]["id"].as_str()), (1, Some("p2")));

        let pack_id = srv.get("/api/voicepacks").1["packs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "Тестовый Пакет")
            .and_then(|p| p["id"].as_str())
            .expect("импортированный пакет не в списке")
            .to_string();
        assert_eq!(
            srv.post("/api/voicepacks/delete", json!({"pack_id": pack_id}))
                .0,
            200
        );
        assert!(!srv.get("/api/voicepacks").1["packs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == pack_id));
        let (st, v) = srv.post("/api/voicepacks/delete", json!({"pack_id": "default"}));
        assert_eq!((st, v["ok"].as_bool()), (400, Some(false)));

        let (st, v) = srv.post("/api/voicepacks/create", json!({"name": "Пакет Тест"}));
        assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
        let created_id = v["pack"]["id"].as_str().unwrap().to_string();
        assert_eq!(
            srv.post(
                "/api/voicepacks/toggle",
                json!({"pack_id": created_id, "enabled": false})
            )
            .0,
            200
        );
        assert_eq!(srv.post("/api/support/dismiss", json!({})).0, 200);
        let (_, sup) = srv.get("/api/support/info");
        assert_eq!(sup["stats"]["donate_prompt_dismissed"], true);
        assert_eq!(
            sup["donation"]["methods"][0]["url"],
            "https://tips.tips/000490393"
        );

        // Удаление внешнего файла: из списка уходит, на диске остаётся; собственный удаляется.
        let external = rec.join("важное-внешнее.wav");
        std::fs::write(&external, b"external file").unwrap();
        let ext_item = srv.get("/api/recordings").1["recordings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "важное-внешнее.wav")
            .expect("внешний файл должен быть в списке")
            .clone();
        assert_eq!(ext_item["owned"], false);
        let (st, v) = srv.post("/api/recordings/delete", json!({"path": external}));
        assert_eq!((st, v["kept"].as_bool()), (200, Some(true)));
        assert!(external.exists(), "внешний файл нельзя удалять");
        assert!(!srv.get("/api/recordings").1["recordings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["name"] == "важное-внешнее.wav"));

        let owned = rec.join("own.wav");
        std::fs::write(&owned, b"own file").unwrap();
        crate::media_registry::mark_owned(&owned);
        let (st, v) = srv.post("/api/recordings/delete", json!({"path": owned}));
        assert_eq!((st, v.get("kept").and_then(Value::as_bool)), (200, None));
        assert!(!owned.exists(), "свою запись удаляем");

        // Видео принимают в расшифровку (декодер: symphonia → ffmpeg-извлечение).
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok()
        {
            let clip = srv.env.path().join("clip_src.mkv");
            let gen_ok = std::process::Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:duration=1",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=c=black:s=64x64:d=1:r=5",
                    "-c:v",
                    "mpeg4",
                    "-c:a",
                    "aac",
                    "-shortest",
                ])
                .arg(&clip)
                .status()
                .is_ok_and(|s| s.success());
            if gen_ok {
                let bytes = std::fs::read(&clip).unwrap();
                let (st, v) = srv.json(
                    "POST",
                    "/api/upload",
                    &[
                        (
                            "X-Filename",
                            "%D0%BA%D0%BB%D0%B8%D0%BF%20%D1%82%D0%B5%D1%81%D1%82.mkv",
                        ),
                        ("Content-Type", "video/x-matroska"),
                    ],
                    &bytes,
                );
                assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
                assert!(rec.join("клип тест.mkv").exists());

                let mute_mp4 = rec.join("mute_video.mp4");
                if std::process::Command::new("ffmpeg")
                    .args([
                        "-nostdin",
                        "-v",
                        "error",
                        "-y",
                        "-f",
                        "lavfi",
                        "-i",
                        "testsrc=duration=1:size=64x64:rate=10",
                        "-c:v",
                        "libx264",
                        "-pix_fmt",
                        "yuv420p",
                    ])
                    .arg(&mute_mp4)
                    .status()
                    .is_ok_and(|s| s.success())
                {
                    let (st, v) = srv.post("/api/transcribe/start", json!({"file": mute_mp4}));
                    #[cfg(feature = "onnx")]
                    assert_eq!(
                        (st, v["ok"].as_bool(), v["error"].as_str()),
                        (400, Some(false), Some("Файл не содержит аудиодорожки"))
                    );
                    #[cfg(not(feature = "onnx"))]
                    {
                        let _ = &v;
                        assert_eq!(st, 501);
                    }
                }

                let test_audio = rec.join("lecture_rec.wav");
                mr_audio::write_stereo_wav(
                    &test_audio,
                    &vec![0.1; 16000],
                    &vec![0.1; 16000],
                    16000,
                )
                .unwrap();
                let test_video_raw = rec.join("temp_src.webm");
                if std::process::Command::new("ffmpeg")
                    .args([
                        "-nostdin",
                        "-v",
                        "error",
                        "-y",
                        "-f",
                        "lavfi",
                        "-i",
                        "testsrc=duration=1:size=64x64:rate=10",
                        "-c:v",
                        "vp9",
                        "-f",
                        "webm",
                    ])
                    .arg(&test_video_raw)
                    .status()
                    .is_ok_and(|s| s.success())
                {
                    let v_bytes = std::fs::read(&test_video_raw).unwrap();
                    let _ = std::fs::remove_file(&test_video_raw);
                    let (st, v) = srv.json(
                        "POST",
                        "/api/recording/attach_video",
                        &[
                            ("X-Audio-Path", &test_audio.to_string_lossy()),
                            ("Content-Type", "video/webm"),
                        ],
                        &v_bytes,
                    );
                    assert_eq!(
                        (st, v["ok"].as_bool(), v["is_video"].as_bool()),
                        (200, Some(true), Some(true))
                    );
                    assert!(
                        Path::new(v["path"].as_str().unwrap()).exists(),
                        "видео файл не создан"
                    );
                }
            }
        }
    }

    /// Тело экспорта больше лимита не должно сохраняться усечённым с `ok: true`.
    #[test]
    fn oversized_export_body_is_rejected() {
        let srv = TestServer::start("export", "");
        let oversized = vec![b'x'; 16 * 1024 * 1024 + 1];
        let (st, v) = srv.json(
            "POST",
            "/api/export/save_dialog?name=big.docx",
            &[("Content-Type", "application/octet-stream")],
            &oversized,
        );
        assert_eq!(
            (st, v["ok"].as_bool()),
            (413, Some(false)),
            "усечённый экспорт недопустим: {v}"
        );
    }

    #[test]
    fn voiceprint_save_with_embedding_and_audio_keeps_metadata_fallback() {
        let srv = TestServer::start("vp-meta", "rec");
        let wav = srv.save_dir.join("sample.wav");
        mr_audio::write_mono_wav(&wav, &vec![0.1f32; 16_000], 16_000).unwrap();
        let emb: Vec<f64> = (0..mr_ml::EMBEDDING_DIM)
            .map(|i| i as f64 / mr_ml::EMBEDDING_DIM as f64)
            .collect();
        let (st, v) = srv.post(
            "/api/voiceprints/save",
            json!({
                "name": "Тестовый Метаданные",
                "embedding": emb,
                "audio_file": "sample.wav",
                "sample_start": 0.0,
                "sample_end": 1.0,
                "old_name": "",
            }),
        );
        assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
        let vp: Value = serde_json::from_str(
            &std::fs::read_to_string(srv.env.path().join("packs/default/voiceprints.json"))
                .unwrap(),
        )
        .unwrap();
        assert!(vp["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "Тестовый Метаданные"
                && p["prototypes"].as_array().is_some_and(|a| !a.is_empty())));
    }

    #[test]
    fn recordings_search_matches_transcript_and_summary() {
        let srv = TestServer::start("search", "");
        let rec = srv.save_dir.join("rec_01.wav");
        std::fs::write(&rec, b"RIFF").unwrap();
        let long_text = format!("{} проверка длинной строки", "слово ".repeat(24));
        std::fs::write(
            srv.save_dir.join("rec_01.transcript.json"),
            serde_json::to_vec(&json!({
                "utterances": [
                    {"start": 12.5, "speaker": "Speaker_01", "text": "TokenAlpha check"},
                    {"start": 30.0, "speaker": "Speaker_02", "text": "Second TokenAlpha"},
                    {"start": 45.0, "speaker": "Иван Петров", "text": long_text},
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            srv.save_dir.join("rec_01.summary.md"),
            "## Summary\nTokenBeta\n",
        )
        .unwrap();

        let expected = rec.to_string_lossy().to_string();
        let (st, v) = srv.get("/api/recordings/search?q=tokenalpha");
        assert_eq!(st, 200);
        let m = &v["matches"].as_array().unwrap()[0];
        assert_eq!(
            (
                &m["path"],
                &m["source"],
                &m["time_sec"],
                &m["speaker"],
                &m["count"]
            ),
            (
                &json!(expected),
                &json!("transcript"),
                &json!(12.5),
                &json!("Speaker_01"),
                &json!(2)
            )
        );
        assert!(m["snippet"].as_str().unwrap().contains("TokenAlpha"));

        for (q, src) in [
            ("speaker_01", "transcript"),
            ("tokenbeta", "summary"),
            ("%D0%B4%D0%BB%D0%B8%D0%BD", "transcript"),
            ("%D0%BF%D0%B5%D1%82%D1%80%D0%BE%D0%B2", "transcript"),
        ] {
            let (st, v) = srv.get(&format!("/api/recordings/search?q={q}"));
            let arr = v["matches"].as_array().unwrap();
            assert_eq!((st, arr.len()), (200, 1), "query={q}");
            assert_eq!(
                (&arr[0]["path"], &arr[0]["source"]),
                (&json!(expected), &json!(src))
            );
        }

        // Обновление файла на диске должно сбрасывать кэш по размеру и mtime.
        std::fs::write(
            srv.save_dir.join("rec_01.summary.md"),
            "## Summary\nTokenGamma обновлено\n",
        )
        .unwrap();
        assert!(srv.get("/api/recordings/search?q=tokenbeta").1["matches"]
            .as_array()
            .unwrap()
            .is_empty());
        assert_eq!(
            srv.get("/api/recordings/search?q=tokengamma").1["matches"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(srv.get("/api/recordings/search?q=").1["matches"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn people_get_syncs_and_deduplicates_external_under_lock() {
        let srv = TestServer::start("people-sync", "");
        std::fs::create_dir_all(srv.env.path().join("packs/default")).unwrap();
        let emb: Vec<f64> = (0..mr_ml::EMBEDDING_DIM).map(|_| 0.1).collect();
        std::fs::write(
            srv.env.path().join("packs/default/voiceprints.json"),
            serde_json::to_vec(&json!({
                "version": 3,
                "embedding_space": crate::voiceprints::EMBEDDING_SPACE,
                "profiles": [
                    {"name": "Спикер 1", "embedding": emb},
                    {"name": "Спикер 2", "embedding": emb}
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            srv.env.path().join("external_people.json"),
            serde_json::to_vec(
                &json!([{"name": "  спикер 1  ", "role": "Гость", "is_external": true}]),
            )
            .unwrap(),
        )
        .unwrap();

        let port = srv.port;
        let workers: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(move || {
                    let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
                    s.write_all(
                        b"GET /api/people HTTP/1.0\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
                    let mut raw = Vec::new();
                    s.read_to_end(&mut raw).unwrap();
                    let text = String::from_utf8_lossy(&raw);
                    let bstart = text.find("\r\n\r\n").unwrap() + 4;
                    serde_json::from_slice::<Value>(&raw[bstart..]).unwrap()
                })
            })
            .collect();
        for w in workers {
            assert_eq!(w.join().unwrap()["people"].as_array().unwrap().len(), 2);
        }
        let saved: Vec<Value> = serde_json::from_str(
            &std::fs::read_to_string(srv.env.path().join("external_people.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(saved.len(), 2, "{saved:?}");
    }

    #[test]
    fn models_cancel_route_cancels_single_or_all_and_emits_cancelled_event() {
        let srv = TestServer::start("models-cancel", "");
        let (st, v) = srv.post("/api/models/cancel", json!({"model_id": "missing"}));
        assert_eq!(
            (st, v["ok"].as_bool(), v["cancelled"].as_bool()),
            (200, Some(true), Some(false))
        );

        let g1 = http::transcribe_api::try_register_model_download("model-a").unwrap();
        let g2 = http::transcribe_api::try_register_model_download("model-b").unwrap();

        let (st, v) = srv.post("/api/models/cancel", json!({"model_id": "model-a"}));
        assert_eq!((st, v["cancelled"].as_bool()), (200, Some(true)));
        assert!(g1.is_cancelled() && !g2.is_cancelled());

        let (st, v) = srv.post("/api/models/cancel", json!({}));
        assert_eq!((st, v["cancelled"].as_bool()), (200, Some(true)));
        assert!(g2.is_cancelled());

        #[cfg(feature = "onnx")]
        {
            let (_, cursor, _) = crate::transcribe::take_new_events(usize::MAX);
            crate::transcribe::start_model_download();
            http::transcribe_api::finish_model_download(
                "model-a",
                "asr",
                Err(mr_models::ModelsError::Cancelled),
            );
            let (events, _, _) = crate::transcribe::take_new_events(cursor);
            assert!(events.iter().any(|ev| {
                ev["type"] == "model-done"
                    && ev["ok"] == false
                    && ev["cancelled"] == true
                    && ev["model_id"] == "model-a"
                    && ev["error"] == "Скачивание отменено"
            }));
        }

        drop(g1);
        drop(g2);
        assert_eq!(
            srv.post("/api/models/cancel", json!({})).1["cancelled"],
            false
        );
    }

    #[test]
    fn models_update_rejects_duplicate_download_until_guard_dropped() {
        let srv = TestServer::start("models-dup", "");
        let g1 = http::transcribe_api::try_register_model_download("vad-silero-v6")
            .expect("первая регистрация модели должна выдавать guard");
        assert!(http::transcribe_api::try_register_model_download("vad-silero-v6").is_none());
        drop(http::transcribe_api::try_register_model_download("asr-gigaam-v4-rnnt-int8").unwrap());

        #[cfg(feature = "onnx")]
        let (_, cursor, running_before) = crate::transcribe::take_new_events(usize::MAX);

        let (st, v) = srv.post("/api/models/update", json!({"model_id": "vad-silero-v6"}));
        assert_eq!(
            (
                st,
                v["ok"].as_bool(),
                v["error_code"].as_str(),
                v["retryable"].as_bool(),
                v["error"].as_str()
            ),
            (
                409,
                Some(false),
                Some("busy_download"),
                Some(true),
                Some("Скачивание этой модели уже идёт")
            )
        );

        #[cfg(feature = "onnx")]
        {
            let (events, _, running_after) = crate::transcribe::take_new_events(cursor);
            assert!(
                events.is_empty(),
                "отклонённый 409 не должен слать SSE: {events:?}"
            );
            assert_eq!(running_after, running_before);
        }

        assert_eq!(
            srv.post("/api/models/cancel", json!({"model_id": "vad-silero-v6"}))
                .1["cancelled"],
            true
        );
        assert!(g1.is_cancelled());
        drop(g1);
        drop(http::transcribe_api::try_register_model_download("vad-silero-v6").unwrap());
    }
}
