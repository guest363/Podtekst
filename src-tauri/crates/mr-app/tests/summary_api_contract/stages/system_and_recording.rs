use super::*;

pub(crate) fn system_and_recording(c: &Contract, renamed: &str) {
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
}
