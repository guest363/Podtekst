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

mod endpoints_roundtrip;
mod export;
mod models;
mod people;
mod recordings_search;
mod statics;
mod voiceprints;
