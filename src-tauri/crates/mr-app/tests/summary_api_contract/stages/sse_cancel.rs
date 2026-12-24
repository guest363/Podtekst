use super::*;

pub(crate) fn sse_cancel(c: &Contract, renamed: &str) {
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
}
