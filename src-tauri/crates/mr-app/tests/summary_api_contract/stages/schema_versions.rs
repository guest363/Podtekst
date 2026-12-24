use super::*;

pub(crate) fn schema_versions(c: &Contract, renamed: &str) -> PathBuf {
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
    json_path
}
