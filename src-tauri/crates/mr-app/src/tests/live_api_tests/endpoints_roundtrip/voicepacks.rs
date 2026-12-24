use super::*;

pub(super) fn voicepacks(srv: &TestServer) {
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
}
