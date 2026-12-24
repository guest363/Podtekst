use super::*;

pub(super) fn summary_catalog(srv: &TestServer) {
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
}
