use super::*;

#[test]
fn recordings_search_matches_transcript_and_summary() {
    let srv = TestServer::start("search", "");
    let rec = srv.save_dir.join("rec_01.wav");
    std::fs::write(&rec, b"RIFF").unwrap();
    let long_text = format!("{} проверка длинной строки", "слово ".repeat(24));
    std::fs::write(
        srv.save_dir.join("rec_01.transcript.json"),
        serde_json::to_vec(&json!({
            "utterances": [
                {"start": 12.5, "speaker": "Speaker_01", "text": "TokenAlpha check"},
                {"start": 30.0, "speaker": "Speaker_02", "text": "Second TokenAlpha"},
                {"start": 45.0, "speaker": "Иван Петров", "text": long_text},
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        srv.save_dir.join("rec_01.summary.md"),
        "## Summary\nTokenBeta\n",
    )
    .unwrap();

    let expected = rec.to_string_lossy().to_string();
    let (st, v) = srv.get("/api/recordings/search?q=tokenalpha");
    assert_eq!(st, 200);
    let m = &v["matches"].as_array().unwrap()[0];
    assert_eq!(
        (
            &m["path"],
            &m["source"],
            &m["time_sec"],
            &m["speaker"],
            &m["count"]
        ),
        (
            &json!(expected),
            &json!("transcript"),
            &json!(12.5),
            &json!("Speaker_01"),
            &json!(2)
        )
    );
    assert!(m["snippet"].as_str().unwrap().contains("TokenAlpha"));

    for (q, src) in [
        ("speaker_01", "transcript"),
        ("tokenbeta", "summary"),
        ("%D0%B4%D0%BB%D0%B8%D0%BD", "transcript"),
        ("%D0%BF%D0%B5%D1%82%D1%80%D0%BE%D0%B2", "transcript"),
    ] {
        let (st, v) = srv.get(&format!("/api/recordings/search?q={q}"));
        let arr = v["matches"].as_array().unwrap();
        assert_eq!((st, arr.len()), (200, 1), "query={q}");
        assert_eq!(
            (&arr[0]["path"], &arr[0]["source"]),
            (&json!(expected), &json!(src))
        );
    }

    // Обновление файла на диске должно сбрасывать кэш по размеру и mtime.
    std::fs::write(
        srv.save_dir.join("rec_01.summary.md"),
        "## Summary\nTokenGamma обновлено\n",
    )
    .unwrap();
    assert!(srv.get("/api/recordings/search?q=tokenbeta").1["matches"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        srv.get("/api/recordings/search?q=tokengamma").1["matches"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(srv.get("/api/recordings/search?q=").1["matches"]
        .as_array()
        .unwrap()
        .is_empty());
}
