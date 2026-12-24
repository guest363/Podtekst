use super::*;

pub(crate) fn artifact_states(c: &Contract, renamed: &str, json_path: &Path, refs: &[&str]) {
    std::fs::write(json_path, "{broken").unwrap();
    assert_eq!(c.summary(renamed).1["state"], "corrupt");
    c.generate_wait(renamed, json!({"file": renamed, "preset_id": "meeting", "detail": "normal", "source_rev": c.rev(renamed), "force": true}), 20);
    let corrupt = std::fs::read_dir(&c.rec)
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .contains(".summary.json.corrupt.")
        })
        .count();
    assert_eq!(corrupt, 1);

    std::fs::write(
        c.rec.join("short.transcript.json"),
        serde_json::to_vec(&json!({"utterances": []})).unwrap(),
    )
    .unwrap();
    assert_eq!(
        (c.post("/api/summary/classify", json!({"file": "short.wav"}))
            .1["code"]
            .as_str()),
        Some("no_text")
    );
    c.write_transcript("tiny", &["Привет."]);
    assert_eq!(
        (c.post("/api/summary/classify", json!({"file": "tiny.wav"}))
            .1["code"]
            .as_str()),
        Some("too_short")
    );

    let legal_rev = c.write_transcript("legal", refs);
    assert_eq!((c.post("/api/summary/generate", json!({"file": "legal.wav", "preset_id": "legal", "detail": "normal", "source_rev": legal_rev})).1["code"].as_str()), Some("confirmation_required"));
    c.generate_wait("legal.wav", json!({"file": "legal.wav", "preset_id": "legal", "detail": "short", "source_rev": legal_rev, "confirm_sensitive": true}), 20);
    let artifact = c.artifact("legal");
    assert_eq!(
        (
            artifact["preset"]["confirmed_sensitive"].as_bool(),
            artifact["preset"]["id"].as_str()
        ),
        (Some(true), Some("legal"))
    );
}
