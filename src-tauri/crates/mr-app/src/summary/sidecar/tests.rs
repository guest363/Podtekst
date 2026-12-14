use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;

fn serve(status: &'static str, body: impl Into<String>) -> (u16, std::thread::JoinHandle<String>) {
    let body = body.into();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut buf = [0u8; 8192];
        let n = socket.read(&mut buf).unwrap_or(0);
        let request = String::from_utf8_lossy(&buf[..n]).to_string();
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = socket.write_all(response.as_bytes());
        request
    });
    (port, handle)
}

#[test]
fn health_requires_and_sends_bearer() {
    let (port, request) = serve("200 OK", r#"{"status":"ok"}"#);
    assert!(health_ok(port, "secret"));
    let request = request.join().unwrap();
    assert!(
        request
            .to_lowercase()
            .contains("authorization: bearer secret"),
        "{request}"
    );
    let (port, _) = serve("401 Unauthorized", "{}");
    assert!(!health_ok(port, "secret"));
}

#[test]
fn props_mismatch_is_rejected() {
    let ok = serde_json::json!({
        "model_alias": config::model_id(),
        "model_path": "/models/q.gguf",
        "total_slots": 1,
        "default_generation_settings": {"n_ctx": 8192}
    })
    .to_string();
    let (port, _) = serve("200 OK", ok.clone());
    assert!(props_ok(port, "t", Path::new("/models/q.gguf"), 8192));
    let (port, _) = serve("200 OK", ok.replace("8192", "4096"));
    assert!(!props_ok(port, "t", Path::new("/models/q.gguf"), 8192));
    let (port, _) = serve("200 OK", ok.replace(config::model_id(), "other"));
    assert!(!props_ok(port, "t", Path::new("/models/q.gguf"), 8192));
    let dual = serde_json::json!({
        "model_alias": config::model_id(),
        "model_path": "/models/q.gguf",
        "total_slots": 2,
        "default_generation_settings": {"n_ctx": 16384}
    })
    .to_string();
    let (port, _) = serve("200 OK", dual);
    assert!(props_ok(port, "t", Path::new("/models/q.gguf"), 16384));
    let (port, _) = serve("200 OK", r#"{"status":"ok","unloaded":true}"#);
    assert!(!health_ok(port, "t"));
}

#[test]
fn stream_without_done_marker_is_rejected() {
    let data = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n";
    let error = read_stream_with_meta(
        std::io::Cursor::new(data),
        16,
        1024,
        &CancelToken::new(),
        &mut |_| {},
    )
    .unwrap_err();
    assert_eq!(error, BackendError::Crashed);
}

#[test]
fn prefill_reports_progress_without_counting_it_as_output() {
    let data = concat!(
        "data: {\"prompt_progress\":{\"processed\":512}}\n\n",
        ":\n\n",
        "data: {\"prompt_progress\":{\"processed\":512}}\n\n",
        "data: {\"prompt_progress\":{\"processed\":1024}}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
        "data: [DONE]\n\n",
    );
    let mut events = Vec::new();
    let (text, _) = read_stream_with_meta(
        std::io::Cursor::new(data),
        16,
        1024,
        &CancelToken::new(),
        &mut |event| {
            events.push(event.tokens_done);
        },
    )
    .unwrap();
    assert_eq!(text, "ok");
    assert_eq!(events, [0, 0, 16]);
}

#[test]
fn long_completion_fits_the_stream_cap() {
    let frame = concat!(
        r#"data: {"choices":[{"finish_reason":null,"index":0,"delta":{"content":"x"}}],"created":1000000000,"id":"chatcmpl-00000000000000000000000000000000","model":"sum-qwen3-4b-instruct-2507-q4km","object":"chat.completion.chunk","system_fingerprint":"b12182-fd27b2034"}"#,
        "\n\n",
    );
    let mut data = "data: {\"prompt_progress\":{\"processed\":512}}\n\n".repeat(32);
    data.push_str(&frame.repeat(1024));
    data.push_str("data: [DONE]\n\n");
    assert!(data.len() > 256 * 1024);
    let (text, _) = read_stream_with_meta(
        std::io::Cursor::new(data),
        1024,
        stream_cap(1024),
        &CancelToken::new(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(text.len(), 1024);
}

#[test]
fn oversized_stream_is_capped() {
    let line = "data: {\"choices\":[{\"delta\":{\"content\":\"xxxxxxxx\"}}]}\n";
    let data = line.repeat(2000);
    let cancel = CancelToken::new();
    let error = read_stream_with_meta(std::io::Cursor::new(data), 16, 1024, &cancel, &mut |_| {})
        .unwrap_err();
    assert_eq!(error, BackendError::Crashed);
    let good = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\ndata: [DONE]\n";
    let (text, _) = read_stream_with_meta(
        std::io::Cursor::new(good.as_bytes().to_vec()),
        16,
        1024,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(text, "ok");
}

#[test]
fn completion_body_enables_prompt_cache() {
    let req = GenerateRequest {
        model_path: PathBuf::from("/models/q.gguf"),
        system: "sys".to_string(),
        prompt: "usr".to_string(),
        max_tokens: 512,
        n_ctx: 16_384,
        threads: 4,
        temperature: 0.2,
        top_p: 0.9,
        repeat_penalty: 1.08,
        presence_penalty: None,
        seed: 42,
        stop: vec![],
        grammar: Some("root ::= \"ok\"".to_string()),
    };
    let with_grammar = completion_body(&req, true, EngineKind::LlamaCpp);
    assert_eq!(with_grammar["cache_prompt"], true);
    assert_eq!(with_grammar["grammar"], "root ::= \"ok\"");
    let without_grammar = completion_body(&req, false, EngineKind::LlamaCpp);
    assert_eq!(without_grammar["cache_prompt"], true);
    assert!(without_grammar.get("grammar").is_none());

    let strata = completion_body(&req, true, EngineKind::RustingStrata);
    assert!(strata.get("cache_prompt").is_none());
    assert_eq!(strata["reasoning_effort"], "none");
    assert_eq!(strata["chat_template_kwargs"]["enable_thinking"], false);
    assert!(strata.get("stop").is_none());
}

#[test]
fn switch_to_cpu_caps_context_and_clears_gpu_state() {
    let gpu_rt = RuntimeInfo {
        exe: PathBuf::from("/bin/gpu"),
        dir: PathBuf::from("/bin"),
        version: "1".to_string(),
        commit: "abc".to_string(),
    };
    let cpu_rt = RuntimeInfo {
        exe: PathBuf::from("/bin/cpu"),
        dir: PathBuf::from("/bin"),
        version: "1".to_string(),
        commit: "abc".to_string(),
    };
    let mut backend = SidecarBackend::new(
        &gpu_rt,
        "sha".to_string(),
        4,
        99,
        Some("Vulkan0".to_string()),
        Some(PathBuf::from("/lib/vk.so")),
        Some(true),
        Some(cpu_rt),
    );
    backend.switch_to_cpu(32_768);
    assert_eq!(backend.gpu_layers, 0);
    assert_eq!(backend.gpu_device, None);
    assert_eq!(backend.gpu_backend, None);
    assert_eq!(backend.gpu_integrated, None);
    assert!(backend.effective_n_ctx(32_768) <= config::CONTEXT_STANDARD_RAM_TOKENS);
}

#[test]
fn read_stream_with_meta_captures_finish_reason_length() {
    let data = "data: {\"choices\":[{\"delta\":{\"content\":\"part\"},\"finish_reason\":\"length\"}]}\ndata: [DONE]\n";
    let (text, reason) = read_stream_with_meta(
        std::io::Cursor::new(data),
        16,
        1024,
        &CancelToken::new(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(text, "part");
    assert_eq!(reason.as_deref(), Some("length"));
}
