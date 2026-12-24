use super::*;

pub(crate) fn generation_modes(c: &Contract) -> String {
    let pad = "детали ".repeat(65);
    let long: Vec<String> = (0..650)
        .map(|i| {
            format!("Обсудили пункт {i}: решили подготовить отчёт и проверить срок до среды. {pad}")
        })
        .collect();
    let long_refs: Vec<&str> = long.iter().map(String::as_str).collect();
    let long_rev = c.write_transcript("long", &long_refs);
    let mut sse = open_sse(c.port);
    c.generate_wait("long.wav", json!({"file": "long.wav", "preset_id": "meeting", "detail": "normal", "source_rev": long_rev}), 30);
    assert!(read_sse_until_terminal(&mut sse, Duration::from_secs(5)).contains("summary-done"));
    let artifact = c.artifact("long");
    assert_eq!(
        (
            artifact["provenance"]["mode"].as_str(),
            artifact["provenance"]["reduce_levels"].as_u64()
        ),
        (Some("map_reduce"), Some(1))
    );
    assert!(
        artifact["provenance"]["chunks"].as_u64().unwrap() >= 2
            && !artifact["summary"]["sections"]
                .as_array()
                .unwrap()
                .is_empty()
    );

    // Невалидный reduce не теряет job — отдаём заземлённый merge частичных ответов.
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "reduce_invalid");
    c.generate_wait("long.wav", json!({"file": "long.wav", "preset_id": "meeting", "detail": "normal", "source_rev": long_rev, "force": true}), 30);
    let artifact = c.artifact("long");
    assert_eq!(
        (
            artifact["provenance"]["mode"].as_str(),
            artifact["provenance"]["retry_reason"].as_str()
        ),
        (Some("map_reduce"), Some("reduce_invalid"))
    );
    assert!(artifact["provenance"]["parser_recovered"].as_u64().unwrap() >= 1);
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "1");

    let thin_texts: Vec<String> = (0..20)
        .map(|i| format!("Обсудили пункт номер {i} и проверили отчёт по запуску проекта."))
        .collect();
    let thin_refs: Vec<&str> = thin_texts.iter().map(String::as_str).collect();
    let thin_rev = c.write_transcript("thin", &thin_refs);
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "thin_once");
    c.generate_wait("thin.wav", json!({"file": "thin.wav", "preset_id": "meeting", "detail": "normal", "source_rev": thin_rev}), 20);
    let artifact = c.artifact("thin");
    assert!(artifact["provenance"]["parser_retries"].as_u64().unwrap() >= 1);
    assert!(artifact["provenance"]["retry_reason"]
        .as_str()
        .unwrap_or("")
        .contains("output_thin"));
    assert!(artifact["summary"]["items_total"].as_u64().unwrap() >= 2);
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "1");

    let decision_rev = c.write_transcript(
        "decision",
        &[
            "Решили перенести запуск на следующую неделю.",
            "Подготовить отчёт поручили коллегам.",
            "Вопрос по бюджету остался открытым.",
        ],
    );
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "no_decisions");
    c.generate_wait("decision.wav", json!({"file": "decision.wav", "preset_id": "meeting", "detail": "normal", "source_rev": decision_rev}), 20);
    let artifact = c.artifact("decision");
    assert!(artifact["summary"]["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .all(|w| w != "fallback_extracted"));
    assert!(artifact["summary"]["sections"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == "decisions" && !s["items"].as_array().unwrap().is_empty()));
    std::env::set_var("MR_SUMMARY_FAKE_BACKEND", "1");
    decision_rev
}
