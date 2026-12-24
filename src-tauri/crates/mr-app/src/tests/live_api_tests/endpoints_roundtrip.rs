use super::*;

#[test]
fn restored_endpoints_roundtrip() {
    let srv = TestServer::start("live", "rec");
    let rec = &srv.save_dir;

    // Статика нового UI: Svelte-бандл с тем же контрактом (маркеры в бандле).
    let (st, _, body) = srv.raw("GET", "/", &[], &[]);
    assert_eq!(st, 200);
    assert!(
        String::from_utf8_lossy(&body).contains(r#"id="app""#),
        "index.html не Svelte-шелл"
    );
    let (st, _, css) = srv.raw("GET", "/css/app.css", &[], &[]);
    assert_eq!(st, 200);
    assert!(String::from_utf8_lossy(&css).contains("--bg-canvas"));
    let (st, _, js_bytes) = srv.raw("GET", "/js/app.js", &[], &[]);
    assert_eq!(st, 200);
    let js = String::from_utf8_lossy(&js_bytes);
    // Ищем классы, которые реально попадают в собранный бандл: у picker это `summary-picker`.
    for marker in [
        "transcript-grid",
        "summary-block",
        "summary-picker",
        "summary-result",
        "packsListSettings",
    ] {
        assert!(js.contains(marker), "нет маркера {marker}");
    }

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

    let (st, v) = srv.get("/api/recordings");
    assert_eq!(st, 200);
    let item = v["recordings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == saved_name)
        .expect("записи нет в списке")
        .clone();
    assert_eq!(item["date"].as_str().map(str::len), Some(19));
    assert_eq!(item["has_transcript"], false);
    assert_eq!(item["has_summary"], false);
    assert!(item["duration_sec"].as_f64().unwrap_or(0.0) > 0.5);

    // Раздача медиа + HEAD + Range (нужно для сниппетов `#t=` и WebKitGTK/GStreamer).
    let audio_target = format!("/audio/{fname_enc}");
    let (st, hs, body) = srv.raw("GET", &audio_target, &[], &[]);
    assert_eq!(st, 200);
    assert!(hs
        .iter()
        .any(|(k, v)| k == "content-type" && v.starts_with("audio/")));
    assert_eq!(body.len(), wav_bytes.len());
    assert!(hs
        .iter()
        .any(|(k, v)| k == "content-length" && v == &wav_bytes.len().to_string()));
    assert!(!hs
        .iter()
        .any(|(k, v)| k == "transfer-encoding" && v.contains("chunked")));

    let (st, hs, head_body) = srv.raw("HEAD", &audio_target, &[], &[]);
    assert_eq!(st, 200);
    assert!(head_body.is_empty());
    assert!(hs.iter().any(|(k, v)| k == "accept-ranges" && v == "bytes"));
    assert!(hs
        .iter()
        .any(|(k, v)| k == "content-length" && v == &wav_bytes.len().to_string()));

    let (st, hs, part) = srv.raw("GET", &audio_target, &[("Range", "bytes=0-9")], &[]);
    assert_eq!((st, part.len()), (206, 10));
    assert!(hs
        .iter()
        .any(|(k, v)| k == "content-range" && v.starts_with("bytes 0-9/")));

    let (st, hs, tail) = srv.raw("GET", &audio_target, &[("Range", "bytes=-10")], &[]);
    assert_eq!((st, tail.len()), (206, 10));
    assert!(hs.iter().any(|(k, v)| {
        k == "content-range"
            && v == &format!(
                "bytes {}-{}/{}",
                wav_bytes.len() - 10,
                wav_bytes.len() - 1,
                wav_bytes.len()
            )
    }));

    let (st, hs, _) = srv.raw("GET", &audio_target, &[("Range", "bytes=999999-")], &[]);
    assert_eq!(st, 416);
    assert!(hs
        .iter()
        .any(|(k, v)| k == "content-range" && v == &format!("bytes */{}", wav_bytes.len())));
    assert_eq!(srv.raw("GET", "/audio/nope.mp3", &[], &[]).0, 404);

    // Фрагмент спикера из stereo WAV обязан быть моно без эха второго канала.
    let (st, hs, wav) = srv.raw(
        "GET",
        &format!("/api/media/snippet?file={fname_enc}&start=0&end=1&channel=0"),
        &[],
        &[],
    );
    assert_eq!(st, 200);
    assert!(hs
        .iter()
        .any(|(k, v)| k == "content-type" && v == "audio/wav"));
    assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1);

    let (st, v) = srv.post(
        "/api/recordings/rename",
        json!({"path": item["path"], "name": "Совещание с командой"}),
    );
    assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
    assert!(rec.join("Совещание с командой.wav").exists() && !rec.join(saved_name).exists());

    assert_eq!(srv.post("/api/record/mode", json!({"mode": "mix"})).0, 200);
    let (_, v) = srv.get("/api/record/mode");
    assert_eq!(
        (v["mode"].as_str(), v["explicit"].as_bool()),
        (Some("mix"), Some(true))
    );

    let (st, v) = srv.get("/api/record/auto_detect");
    assert_eq!(
        (st, v["ok"].as_bool(), v["mode"].as_str()),
        (200, Some(true), Some("off"))
    );
    assert!(v["supported"].is_boolean() && v["capability"].is_string());
    assert_eq!(
        srv.post("/api/record/auto_detect", json!({"mode": "invalid"}))
            .0,
        400
    );
    let (st, v) = srv.post("/api/record/auto_detect", json!({"mode": "notify"}));
    assert_eq!(
        (st, v["ok"].as_bool(), v["mode"].as_str()),
        (200, Some(true), Some("notify"))
    );
    assert_eq!(
        srv.post("/api/record/auto_detect/dismiss", json!({})).0,
        200
    );
    let (_, v) = srv.get("/api/status");
    assert_eq!(v["auto_detect"]["mode"], "notify");
    assert_eq!(v["auto_detect"]["auto_recording"], false);
    assert!(v["auto_detect"]["prompt"].is_null());
    assert_eq!(
        srv.post("/api/record/auto_detect", json!({"mode": "off"}))
            .0,
        200
    );

    assert_eq!(srv.get("/api/transcribe/auto").1["enabled"], true);
    assert_eq!(
        srv.post("/api/transcribe/auto", json!({"enabled": false}))
            .0,
        200
    );
    assert_eq!(srv.get("/api/transcribe/auto").1["enabled"], false);

    let (_, v) = srv.get("/api/status");
    assert_eq!(v["transcribing"], false);
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    assert!(v["arch"].is_string() && v["self_update"].is_boolean());
    assert_eq!(
        (
            v["features"]["summary"].as_bool(),
            v["summarizing"].as_bool()
        ),
        (Some(true), Some(false))
    );
    assert!(v["summary_supported"].is_boolean());

    // Summary: каталог и базовые коды ошибок живут без модели и runtime.
    let (st, v) = srv.get("/api/summary/presets");
    assert_eq!((st, v["presets"].as_array().map(Vec::len)), (200, Some(10)));
    let (st, v) = srv.get("/api/summary/settings");
    assert_eq!(
        (st, v["capabilities"]["classifier"].as_str()),
        (200, Some("heuristic"))
    );
    let (st, v) = srv.get("/api/summary");
    assert_eq!((st, v["code"].as_str()), (400, Some("no_file")));
    let (st, v) = srv.get("/api/summary?file=nope.wav");
    assert_eq!((st, v["code"].as_str()), (404, Some("no_transcript")));
    for (method, path) in [
        ("GET", "/api/summary/status"),
        ("GET", "/api/summary_stream"),
        ("POST", "/api/summary/edit"),
    ] {
        assert_eq!(srv.raw(method, path, &[], b"{}").0, 404, "{method} {path}");
    }
    let too_big = vec![b'{'; 65 * 1024 + 1];
    let (st, v) = srv.json(
        "POST",
        "/api/summary/classify",
        &[("Content-Type", "application/json")],
        &too_big,
    );
    assert_eq!((st, v["code"].as_str()), (413, Some("body_too_large")));

    // Маршруты очереди расшифровки существуют только в сборке с onnx.
    #[cfg(feature = "onnx")]
    {
        let (st, v) = srv.get("/api/transcribe/queue");
        assert_eq!((st, v["running"].as_bool()), (200, Some(false)));
        assert!(v["queue"].is_array());
        assert_eq!(
            srv.post("/api/transcribe/queue/remove", json!({"file": "nope.wav"}))
                .1["ok"],
            false
        );
        let (st, v) = srv.json(
            "POST",
            "/api/transcribe/queue/clear",
            &[("Content-Type", "application/json")],
            &[],
        );
        assert_eq!(
            (st, v["ok"].as_bool(), v["cleared"].as_u64()),
            (200, Some(true), Some(0))
        );
    }

    let (st, v) = srv.get("/api/hotwords");
    assert_eq!(
        (
            st,
            v["limit"].as_u64(),
            v["presets"].as_array().map(Vec::len)
        ),
        (200, Some(500), Some(4))
    );
    assert_eq!(v["active_presets"].as_array().map(Vec::len), Some(0));
    let (st, v) = srv.post(
        "/api/hotwords",
        json!({"hotwords": ["докер => Docker"], "active_presets": ["it", "unknown"]}),
    );
    assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
    assert_eq!(
        (&v["active_presets"], &v["hotwords"]),
        (&json!(["it"]), &json!(["докер => Docker"]))
    );

    assert_eq!(
        srv.get("/api/system")
            .1
            .pointer("/system/version")
            .and_then(Value::as_str),
        Some(env!("CARGO_PKG_VERSION"))
    );
    let (st, v) = srv.post(
        "/api/system/check",
        json!({"probe_audio": false, "include_optional": false}),
    );
    assert_eq!(
        (st, v["ok"].as_bool(), v["checks"].as_array().map(Vec::len)),
        (200, Some(true), Some(10))
    );
    assert!(srv.get("/api/journal").1["sessions"].is_array());
    assert!(srv.get("/api/crashes").1["items"].is_array());
    assert_eq!(
        srv.get("/api/update/state").1["current"],
        env!("CARGO_PKG_VERSION")
    );

    // Защита от CSRF и DNS rebinding: чужой Origin или Host отбиваются 403.
    assert_eq!(
        srv.raw(
            "GET",
            "/api/status",
            &[("Origin", "https://evil.example")],
            &[]
        )
        .0,
        403
    );
    assert_eq!(
        srv.raw("GET", "/api/status", &[("Host", "evil.example:8765")], &[])
            .0,
        403
    );
    let origin = format!("http://127.0.0.1:{}", srv.port);
    assert_eq!(
        srv.raw("GET", "/api/status", &[("Origin", &origin)], &[]).0,
        200
    );

    assert_eq!(
        srv.post(
            "/api/people/add_external",
            json!({"name": "Тестовый Гость", "role": "Клиент"})
        )
        .0,
        200
    );
    assert!(srv.get("/api/people").1["people"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["name"] == "Тестовый Гость"));
    assert_eq!(
        srv.post(
            "/api/people/update",
            json!({"old_name": "Тестовый Гость", "name": "Гость Обновлён", "role": "Партнёр"})
        )
        .0,
        200
    );
    assert_eq!(
        srv.get("/api/people").1["people"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "Гость Обновлён")
            .and_then(|p| p["role"].as_str()),
        Some("Партнёр")
    );
    assert_eq!(
        srv.post("/api/people/remove", json!({"name": "Гость Обновлён"}))
            .0,
        200
    );
    assert!(!srv.get("/api/people").1["people"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["name"] == "Гость Обновлён"));

    let emb: Vec<f64> = (0..mr_ml::EMBEDDING_DIM)
        .map(|i| i as f64 / mr_ml::EMBEDDING_DIM as f64)
        .collect();
    let (st, v) = srv.post(
        "/api/voiceprints/save",
        json!({"name": "Тестовый Голос", "embedding": emb, "audio_file": "", "old_name": ""}),
    );
    assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
    // Сохранение обязано писать и центроид, и прототип.
    let vp: Value = serde_json::from_str(
        &std::fs::read_to_string(srv.env.path().join("packs/default/voiceprints.json")).unwrap(),
    )
    .unwrap();
    let prof = vp["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Тестовый Голос")
        .expect("профиль не сохранён");
    assert_eq!(
        prof["embedding"].as_array().unwrap().len(),
        mr_ml::EMBEDDING_DIM
    );
    assert_eq!(prof["prototypes"].as_array().unwrap().len(), 1);
    assert!(srv.get("/api/voiceprints").1["voiceprints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["name"] == "Тестовый Голос"));
    let people_res = srv.get("/api/people").1;
    assert!(people_res["voiceprints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n == "Тестовый Голос"));
    assert!(people_res["people"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["name"] == "Тестовый Голос"));

    // После удаления голоса открытая расшифровка не остаётся «узнанной».
    let transcript = rec.join("Совещание с командой.transcript.json");
    std::fs::write(
        &transcript,
        serde_json::to_vec(&json!({
            "meta": {"speakers_info": [{"name": "Тестовый Голос", "matched": true, "matched_name": "Тестовый Голос"}]},
            "utterances": []
        }))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        srv.post(
            "/api/voiceprints/delete",
            json!({"name": "Тестовый Голос", "audio_file": rec.join("Совещание с командой.wav")})
        )
        .0,
        200
    );
    let cleared: Value =
        serde_json::from_str(&std::fs::read_to_string(&transcript).unwrap()).unwrap();
    assert_eq!(cleared["meta"]["speakers_info"][0]["matched"], false);

    // Импорт пакета JSON-бандлом + деталка + поштучное удаление образца.
    let emb1: Vec<Value> = (0..mr_ml::EMBEDDING_DIM)
        .map(|i| json!((i as f64 + 1.0) / mr_ml::EMBEDDING_DIM as f64))
        .collect();
    let emb2: Vec<Value> = (0..mr_ml::EMBEDDING_DIM)
        .map(|i| json!(1.0 - i as f64 / mr_ml::EMBEDDING_DIM as f64))
        .collect();
    let bundle = json!({
        "format": "meeting-recorder-voicepack-v2",
        "manifest": {"id": "test-pack", "name": "Тестовый Пакет"},
        "people": [{"name": "TestVoice1"}],
        "voiceprints": {"version": 3, "profiles": [{
            "name": "TestVoice1", "embedding": emb1, "samples_count": 2, "updated_at": "",
            "prototypes": [
                {"id": "p1", "embedding": emb1, "duration_sec": 1.0, "quality": 1.0, "created_at": "2026-01-01T00:00:00Z", "snippet_relpath": null},
                {"id": "p2", "embedding": emb2, "duration_sec": 2.0, "quality": 1.0, "created_at": "2026-01-02T00:00:00Z", "snippet_relpath": null},
            ],
        }]},
    });
    let (st, v) = srv.json(
        "POST",
        "/api/voicepacks/import",
        &[
            ("Content-Type", "application/octet-stream"),
            ("X-Filename", "test.voicepack.json"),
        ],
        &serde_json::to_vec(&bundle).unwrap(),
    );
    assert_eq!((st, v["ok"].as_bool()), (200, Some(true)), "import: {v}");
    let (_, det) = srv.get("/api/voiceprints/detail?name=TestVoice1");
    assert_eq!(
        (
            det["ok"].as_bool(),
            det["prototypes"].as_array().map(Vec::len)
        ),
        (Some(true), Some(2))
    );
    assert!(
        det["consistency"]["status"].is_string() && det["prototypes"][0].get("suspect").is_some()
    );
    assert_eq!(
        srv.post(
            "/api/voiceprints/delete_sample",
            json!({"name": "TestVoice1", "prototype_id": "p1"})
        )
        .0,
        200
    );
    let protos = srv.get("/api/voiceprints/detail?name=TestVoice1").1["prototypes"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!((protos.len(), protos[0]["id"].as_str()), (1, Some("p2")));

    let pack_id = srv.get("/api/voicepacks").1["packs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Тестовый Пакет")
        .and_then(|p| p["id"].as_str())
        .expect("импортированный пакет не в списке")
        .to_string();
    assert_eq!(
        srv.post("/api/voicepacks/delete", json!({"pack_id": pack_id}))
            .0,
        200
    );
    assert!(!srv.get("/api/voicepacks").1["packs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["id"] == pack_id));
    let (st, v) = srv.post("/api/voicepacks/delete", json!({"pack_id": "default"}));
    assert_eq!((st, v["ok"].as_bool()), (400, Some(false)));

    let (st, v) = srv.post("/api/voicepacks/create", json!({"name": "Пакет Тест"}));
    assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
    let created_id = v["pack"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        srv.post(
            "/api/voicepacks/toggle",
            json!({"pack_id": created_id, "enabled": false})
        )
        .0,
        200
    );
    assert_eq!(srv.post("/api/support/dismiss", json!({})).0, 200);
    let (_, sup) = srv.get("/api/support/info");
    assert_eq!(sup["stats"]["donate_prompt_dismissed"], true);
    assert_eq!(
        sup["donation"]["methods"][0]["url"],
        "https://tips.tips/000490393"
    );

    // Удаление внешнего файла: из списка уходит, на диске остаётся; собственный удаляется.
    let external = rec.join("важное-внешнее.wav");
    std::fs::write(&external, b"external file").unwrap();
    let ext_item = srv.get("/api/recordings").1["recordings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "важное-внешнее.wav")
        .expect("внешний файл должен быть в списке")
        .clone();
    assert_eq!(ext_item["owned"], false);
    let (st, v) = srv.post("/api/recordings/delete", json!({"path": external}));
    assert_eq!((st, v["kept"].as_bool()), (200, Some(true)));
    assert!(external.exists(), "внешний файл нельзя удалять");
    assert!(!srv.get("/api/recordings").1["recordings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["name"] == "важное-внешнее.wav"));

    let owned = rec.join("own.wav");
    std::fs::write(&owned, b"own file").unwrap();
    crate::media_registry::mark_owned(&owned);
    let (st, v) = srv.post("/api/recordings/delete", json!({"path": owned}));
    assert_eq!((st, v.get("kept").and_then(Value::as_bool)), (200, None));
    assert!(!owned.exists(), "свою запись удаляем");

    // Видео принимают в расшифровку (декодер: symphonia → ffmpeg-извлечение).
    if std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok()
    {
        let clip = srv.env.path().join("clip_src.mkv");
        let gen_ok = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=64x64:d=1:r=5",
                "-c:v",
                "mpeg4",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&clip)
            .status()
            .is_ok_and(|s| s.success());
        if gen_ok {
            let bytes = std::fs::read(&clip).unwrap();
            let (st, v) = srv.json(
                "POST",
                "/api/upload",
                &[
                    (
                        "X-Filename",
                        "%D0%BA%D0%BB%D0%B8%D0%BF%20%D1%82%D0%B5%D1%81%D1%82.mkv",
                    ),
                    ("Content-Type", "video/x-matroska"),
                ],
                &bytes,
            );
            assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
            assert!(rec.join("клип тест.mkv").exists());

            let mute_mp4 = rec.join("mute_video.mp4");
            if std::process::Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc=duration=1:size=64x64:rate=10",
                    "-c:v",
                    "libx264",
                    "-pix_fmt",
                    "yuv420p",
                ])
                .arg(&mute_mp4)
                .status()
                .is_ok_and(|s| s.success())
            {
                let (st, v) = srv.post("/api/transcribe/start", json!({"file": mute_mp4}));
                #[cfg(feature = "onnx")]
                assert_eq!(
                    (st, v["ok"].as_bool(), v["error"].as_str()),
                    (400, Some(false), Some("Файл не содержит аудиодорожки"))
                );
                #[cfg(not(feature = "onnx"))]
                {
                    let _ = &v;
                    assert_eq!(st, 501);
                }
            }

            let test_audio = rec.join("lecture_rec.wav");
            mr_audio::write_stereo_wav(&test_audio, &vec![0.1; 16000], &vec![0.1; 16000], 16000)
                .unwrap();
            let test_video_raw = rec.join("temp_src.webm");
            if std::process::Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc=duration=1:size=64x64:rate=10",
                    "-c:v",
                    "vp9",
                    "-f",
                    "webm",
                ])
                .arg(&test_video_raw)
                .status()
                .is_ok_and(|s| s.success())
            {
                let v_bytes = std::fs::read(&test_video_raw).unwrap();
                let _ = std::fs::remove_file(&test_video_raw);
                let (st, v) = srv.json(
                    "POST",
                    "/api/recording/attach_video",
                    &[
                        ("X-Audio-Path", &test_audio.to_string_lossy()),
                        ("Content-Type", "video/webm"),
                    ],
                    &v_bytes,
                );
                assert_eq!(
                    (st, v["ok"].as_bool(), v["is_video"].as_bool()),
                    (200, Some(true), Some(true))
                );
                assert!(
                    Path::new(v["path"].as_str().unwrap()).exists(),
                    "видео файл не создан"
                );
            }
        }
    }
}
