use super::*;

#[test]
fn models_cancel_route_cancels_single_or_all_and_emits_cancelled_event() {
    let srv = TestServer::start("models-cancel", "");
    let (st, v) = srv.post("/api/models/cancel", json!({"model_id": "missing"}));
    assert_eq!(
        (st, v["ok"].as_bool(), v["cancelled"].as_bool()),
        (200, Some(true), Some(false))
    );

    let g1 = http::transcribe_api::try_register_model_download("model-a").unwrap();
    let g2 = http::transcribe_api::try_register_model_download("model-b").unwrap();

    let (st, v) = srv.post("/api/models/cancel", json!({"model_id": "model-a"}));
    assert_eq!((st, v["cancelled"].as_bool()), (200, Some(true)));
    assert!(g1.is_cancelled() && !g2.is_cancelled());

    let (st, v) = srv.post("/api/models/cancel", json!({}));
    assert_eq!((st, v["cancelled"].as_bool()), (200, Some(true)));
    assert!(g2.is_cancelled());

    #[cfg(feature = "onnx")]
    {
        let (_, cursor, _) = crate::transcribe::take_new_events(usize::MAX);
        crate::transcribe::start_model_download();
        http::transcribe_api::finish_model_download(
            "model-a",
            "asr",
            Err(mr_models::ModelsError::Cancelled),
        );
        let (events, _, _) = crate::transcribe::take_new_events(cursor);
        assert!(events.iter().any(|ev| {
            ev["type"] == "model-done"
                && ev["ok"] == false
                && ev["cancelled"] == true
                && ev["model_id"] == "model-a"
                && ev["error"] == "Скачивание отменено"
        }));
    }

    drop(g1);
    drop(g2);
    assert_eq!(
        srv.post("/api/models/cancel", json!({})).1["cancelled"],
        false
    );
}

#[test]
fn models_update_rejects_duplicate_download_until_guard_dropped() {
    let srv = TestServer::start("models-dup", "");
    let g1 = http::transcribe_api::try_register_model_download("vad-silero-v6")
        .expect("первая регистрация модели должна выдавать guard");
    assert!(http::transcribe_api::try_register_model_download("vad-silero-v6").is_none());
    drop(http::transcribe_api::try_register_model_download("asr-gigaam-v4-rnnt-int8").unwrap());

    #[cfg(feature = "onnx")]
    let (_, cursor, running_before) = crate::transcribe::take_new_events(usize::MAX);

    let (st, v) = srv.post("/api/models/update", json!({"model_id": "vad-silero-v6"}));
    assert_eq!(
        (
            st,
            v["ok"].as_bool(),
            v["error_code"].as_str(),
            v["retryable"].as_bool(),
            v["error"].as_str()
        ),
        (
            409,
            Some(false),
            Some("busy_download"),
            Some(true),
            Some("Скачивание этой модели уже идёт")
        )
    );

    #[cfg(feature = "onnx")]
    {
        let (events, _, running_after) = crate::transcribe::take_new_events(cursor);
        assert!(
            events.is_empty(),
            "отклонённый 409 не должен слать SSE: {events:?}"
        );
        assert_eq!(running_after, running_before);
    }

    assert_eq!(
        srv.post("/api/models/cancel", json!({"model_id": "vad-silero-v6"}))
            .1["cancelled"],
        true
    );
    assert!(g1.is_cancelled());
    drop(g1);
    drop(http::transcribe_api::try_register_model_download("vad-silero-v6").unwrap());
}
