use super::*;

pub(super) fn voiceprints(srv: &TestServer, rec: &Path) {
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
}
