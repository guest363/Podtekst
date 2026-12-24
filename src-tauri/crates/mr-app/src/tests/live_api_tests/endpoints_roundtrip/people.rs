use super::*;

pub(super) fn people(srv: &TestServer) {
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
}
