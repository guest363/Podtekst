use super::*;

pub(crate) fn stale_and_headless(c: &Contract, renamed: &str) {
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
}
