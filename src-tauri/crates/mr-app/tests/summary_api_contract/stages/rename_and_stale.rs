use super::*;

pub(crate) fn rename_and_stale(c: &Contract, file: &str, json_path: &Path) -> &'static str {
    let item = c.get("/api/recordings").1["recordings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == file)
        .expect("записи нет")
        .clone();
    assert_eq!(
        (
            item["has_summary"].as_bool(),
            item["has_transcript"].as_bool()
        ),
        (Some(true), Some(true))
    );

    let (st, v) = c.post(
        "/api/recordings/rename",
        json!({"path": item["path"], "name": "contract-renamed"}),
    );
    assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
    let renamed = "contract-renamed.wav";
    assert!(
        c.rec.join("contract-renamed.summary.json").is_file()
            && c.rec.join("contract-renamed.summary.md").is_file()
            && !json_path.exists()
    );
    let (st, v) = c.summary(renamed);
    assert_eq!((st, v["state"].as_str()), (200, Some("fresh")));
    // Абсолютный путь идёт через тот же резолвер: относительный ключ не меняется.
    let abs = c.rec.join(renamed);
    let (st, v) = c.summary(&abs.to_string_lossy());
    assert_eq!((st, v["state"].as_str()), (200, Some("fresh")));
    assert!(v["summary"].is_object());

    #[cfg(unix)]
    {
        let outside = c.base.join("outside.wav");
        std::fs::write(&outside, b"not-audio").unwrap();
        let link = c.rec.join("evil.wav");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let (st, v) = c.post("/api/summary/generate", json!({"file": "evil.wav", "preset_id": "meeting", "detail": "normal", "source_rev": c.rev(renamed), "force": true}));
        assert_eq!((st, v["code"].as_str()), (404, Some("outside_save_dir")));
    }

    let (st, v) = c.post(
        "/api/transcript/edit",
        json!({"file": renamed, "old_speaker": "Спикер 2", "speaker": "Участник"}),
    );
    assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
    assert!(v["rev"].is_string());
    assert_eq!(c.summary(renamed).1["state"], "stale");
    renamed
}
