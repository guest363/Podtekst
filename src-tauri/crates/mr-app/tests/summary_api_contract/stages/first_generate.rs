use super::*;

pub(crate) fn first_generate(c: &Contract, file: &str, rev: &str, md_before: &str) -> PathBuf {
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
    json_path
}
