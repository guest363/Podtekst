use super::*;

pub(super) struct UploadedWav {
    pub(super) fname_enc: &'static str,
    pub(super) saved_name: &'static str,
    pub(super) bytes: Vec<u8>,
}

pub(super) fn upload_metrics(srv: &TestServer, rec: &Path) -> UploadedWav {
    // Настоящий WAV через mr-audio + имя с кириллицей и пробелом.
    let wav_src = rec.join("src.wav");
    mr_audio::write_stereo_wav(&wav_src, &vec![0.1; 16000], &vec![0.1; 16000], 16000).unwrap();
    let wav_bytes = std::fs::read(&wav_src).unwrap();
    let fname_enc = "%D1%82%D0%B5%D1%81%D1%82%20%D0%B7%D0%B2%D1%83%D0%BA.wav";
    let (st, v) = srv.json(
        "POST",
        "/api/upload",
        &[("X-Filename", fname_enc), ("Content-Type", "audio/wav")],
        &wav_bytes,
    );
    assert_eq!((st, v["ok"].as_bool()), (200, Some(true)), "upload: {v}");
    let saved_name = "тест звук.wav";
    assert!(rec.join(saved_name).exists(), "файл не сохранён на диск");

    let (st, v) = srv.get(&format!("/api/transcript/metrics?file={fname_enc}"));
    assert_eq!(st, 404);
    assert!(v.get("error").is_some());

    let transcript = json!({
        "schema": 1,
        "meta": {
            "audio": saved_name,
            "speakers_info": [
                {"id": "spk-A", "name": "Спикер A", "matched_name": "Я"},
                {"id": "spk-B", "name": "Собеседник", "matched_name": null}
            ]
        },
        "utterances": [
            {"start": 0.0, "end": 0.5, "speaker": "Спикер A", "channel": 0, "text": "раз два"},
            {"start": 0.6, "end": 1.0, "speaker": "Собеседник", "channel": 1, "text": "да"}
        ]
    });
    std::fs::write(
        rec.join("тест звук.transcript.json"),
        serde_json::to_vec(&transcript).unwrap(),
    )
    .unwrap();
    let (st, v) = srv.get(&format!("/api/transcript/metrics?file={fname_enc}"));
    assert_eq!(st, 200, "метрики не посчитались: {v}");
    assert_eq!(v["schema"], 1);
    assert!(v.get("totals").is_some());
    let speakers = v["speakers"].as_array().unwrap();
    assert_eq!(speakers.len(), 2);
    assert!(speakers.iter().any(|s| s["name"] == "Я"));
    let share: f64 = speakers.iter().filter_map(|s| s["share"].as_f64()).sum();
    assert!((share - 1.0).abs() < 0.01, "доли не сходятся: {share}");
    assert_eq!(srv.delete("/api/metrics/baseline").0, 200);
    UploadedWav {
        fname_enc,
        saved_name,
        bytes: wav_bytes,
    }
}
