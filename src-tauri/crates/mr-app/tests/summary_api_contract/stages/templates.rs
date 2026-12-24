use super::*;

pub(crate) fn templates(c: &Contract, decision_rev: &str) {
    // Пользовательские шаблоны: неизменяемость встроенных, CRUD, инвалидация кэша и default_preset.
    assert_eq!(c.post("/api/summary/templates", json!({"id": "meeting", "label": "Попытка подмены", "sections": [{"title": "Тезисы", "role": "plain"}]})).1["code"], "builtin_immutable");
    assert_eq!(
        c.delete("/api/summary/templates?id=spin").1["code"],
        "builtin_immutable"
    );
    let (st, v) = c.post("/api/summary/templates", json!({
        "label": "Тестовый протокол",
        "domain": "Проверка пользовательских шаблонов.",
        "protocol_mode": "strict",
        "ignore_chatter": true,
        "hide_empty": true,
        "sections": [
            {"id": "facts", "title": "Позиции сторон", "hint": "отдельно по каждому", "role": "plain"},
            {"id": "steps", "title": "Поручения суда", "hint": "с датами", "role": "task"}
        ]
    }));
    assert_eq!(
        (
            st,
            v["preset"]["kind"].as_str(),
            v["preset"]["editable"].as_bool(),
            v["preset"]["protocol_mode"].as_str(),
            v["presets"].as_array().map(Vec::len)
        ),
        (200, Some("custom"), Some(true), Some("strict"), Some(11))
    );
    let custom_id = v["preset"]["id"].as_str().unwrap().to_string();
    let pv1 = v["preset"]["prompt_version"].as_str().unwrap().to_string();

    let sum_view = c.generate_wait("decision.wav", json!({"file": "decision.wav", "preset_id": custom_id, "detail": "normal", "source_rev": decision_rev}), 20);
    assert_eq!(sum_view["summary"]["preset_id"], custom_id);
    assert!(sum_view["summary"]["sections"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == "facts"));
    let (st, v) = c.post("/api/summary/generate", json!({"file": "decision.wav", "preset_id": custom_id, "detail": "normal", "source_rev": decision_rev}));
    assert_eq!((st, v["cached"].as_bool()), (200, Some(true)));

    // Правка раздела меняет prompt_version и сбрасывает кэш без force.
    let (st, v) = c.post("/api/summary/templates", json!({
        "id": custom_id,
        "label": "Тестовый протокол",
        "domain": "Проверка пользовательских шаблонов.",
        "protocol_mode": "strict",
        "sections": [
            {"id": "facts", "title": "Доводы и факты", "hint": "цифры дословно", "role": "plain"},
            {"id": "steps", "title": "Поручения суда", "hint": "с датами", "role": "task"}
        ]
    }));
    assert_eq!(st, 200);
    assert_ne!(pv1, v["preset"]["prompt_version"].as_str().unwrap());
    c.generate_wait("decision.wav", json!({"file": "decision.wav", "preset_id": custom_id, "detail": "normal", "source_rev": decision_rev}), 20);

    assert_eq!(
        c.post(
            "/api/summary/settings",
            json!({"default_preset": custom_id})
        )
        .0,
        200
    );
    let (st, v) = c.get("/api/summary/templates");
    assert_eq!((st, v["code"].as_str()), (405, Some("method_not_allowed")));
    let (st, v) = c.delete(&format!("/api/summary/templates?id=%20{custom_id}%20"));
    assert_eq!((st, v["presets"].as_array().map(Vec::len)), (200, Some(10)));
    assert!(c.get("/api/summary/settings").1["settings"]["default_preset"].is_null());
}
