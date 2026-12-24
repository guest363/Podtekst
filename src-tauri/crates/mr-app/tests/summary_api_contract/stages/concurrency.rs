use super::*;

pub(crate) fn concurrency(c: &Contract, renamed: &'static str) {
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
}
