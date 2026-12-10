use super::*;

fn utt(start: f64, end: f64, speaker: &str, text: &str) -> Utterance {
    Utterance {
        start,
        end,
        speaker: speaker.into(),
        text: text.into(),
    }
}

#[test]
fn digest_golden_vector() {
    let utterances = [
        utt(0.0, 1.5, "Спикер 1", "Привет, коллеги."),
        utt(1.5, 3.0, "Спикер 2", "Начнём."),
    ];
    assert_eq!(
        source_rev(&utterances),
        "df83afb242b2c7e81a47800cc198ae0f4634bf78fc4846846cd8dd09f52ab866"
    );
    assert_eq!(
        source_rev(&[]),
        "103b92e45253890820db806383c5f4c25ae009d8cbada5f175afac93ddd445d1"
    );
}

#[test]
fn digest_ignores_field_order_and_extra_fields() {
    let a = r#"{"utterances":[{"start":0.0,"end":1.0,"speaker":"A","text":"ok","words":[],"ctc_used":true}]}"#;
    let b = r#"{"meta":{"x":1},"utterances":[{"text":"ok","speaker":"A","end":1.0,"start":0.0,"silhouette":0.4}]}"#;
    let ta = Transcript::from_json(a).unwrap();
    let tb = Transcript::from_json(b).unwrap();
    assert_eq!(source_rev(&ta.utterances), source_rev(&tb.utterances));
    assert_ne!(
        source_rev(&ta.utterances),
        source_rev(&[utt(0.0, 1.0, "A", "ok!")])
    );
    assert_ne!(
        source_rev(&ta.utterances),
        source_rev(&[utt(0.0, 1.0, "B", "ok")])
    );
}

#[test]
fn unsupported_schema_is_rejected() {
    let err = parse_artifact(r#"{"schema":"podtekst.summary/v2","schema_minor":0}"#).unwrap_err();
    assert!(matches!(err, SummaryError::SchemaUnsupported(_)));
    assert!(parse_artifact(r#"{"nope":true}"#).is_err());
}

#[test]
fn item_confidence_v1_2_roundtrips_and_markdown_renders_low_only() {
    let legacy: SummaryItem =
        serde_json::from_str(r#"{"text":"Пункт","role":"plain","source_turns":[0]}"#).unwrap();
    assert_eq!(legacy.confidence, None);
    assert_eq!(legacy.confidence_note, None);

    let low_json = serde_json::to_string(&SummaryItem {
        text: "Черновик решения".into(),
        role: SectionRole::Decision,
        task: None,
        source_turns: vec![1],
        confidence: Some(ItemConfidence::Low),
        confidence_note: Some("формулировка спорная".into()),
    })
    .unwrap();
    let parsed_low: SummaryItem = serde_json::from_str(&low_json).unwrap();
    assert_eq!(parsed_low.confidence, Some(ItemConfidence::Low));
    assert_eq!(
        parsed_low.confidence_note.as_deref(),
        Some("формулировка спорная")
    );

    let mut artifact =
        parse_artifact(include_str!("../../tests/golden/summary-artifact.json")).unwrap();
    artifact.summary.sections[0].items.push(parsed_low);
    let md = artifact.to_markdown();
    assert!(md.contains("*(неточно: формулировка спорная)*"), "{md}");
}

#[test]
fn apply_speaker_rename_updates_task_assignee_text_and_rev() {
    let mut artifact =
        parse_artifact(include_str!("../../tests/golden/summary-artifact.json")).unwrap();
    artifact.summary.sections.push(SummarySection {
        id: "tasks".into(),
        title: "Задачи".into(),
        role: SectionRole::Task,
        items: vec![SummaryItem {
            text: "Собеседник 1 подготовит стенд; без пересечения с Собеседник 10.".into(),
            role: SectionRole::Task,
            task: Some(TaskMeta {
                assignee: Some("Собеседник 1".into()),
                deadline: None,
                deadline_source: DeadlineSource::Model,
            }),
            source_turns: vec![0],
            confidence: None,
            confidence_note: None,
        }],
    });
    let changed =
        artifact.apply_speaker_rename(&["Собеседник 1".into()], "Алексей", Some("new-rev"));
    assert!(changed);
    let task_item = &artifact.summary.sections.last().unwrap().items[0];
    assert_eq!(
        task_item.task.as_ref().unwrap().assignee.as_deref(),
        Some("Алексей")
    );
    assert_eq!(
        task_item.text,
        "Алексей подготовит стенд; без пересечения с Собеседник 10."
    );
    assert_eq!(artifact.source.rev, "new-rev");
}

#[test]
fn apply_speaker_rename_sorts_aliases_longest_first_and_folds_case_yo() {
    let mut artifact =
        parse_artifact(include_str!("../../tests/golden/summary-artifact.json")).unwrap();
    artifact.summary.sections[0].items[0].text = "фёдор петров и ФЕДОР проверили отчёт.".to_owned();
    let changed = artifact.apply_speaker_rename(
        &["Федор".into(), "Федор Петров".into()],
        "Участник А",
        Some("rev-2"),
    );
    assert!(changed);
    assert_eq!(
        artifact.summary.sections[0].items[0].text,
        "Участник А и Участник А проверили отчёт."
    );
}

#[test]
fn enforce_caps_drops_custom_tail_when_drop_order_absent() {
    let mut artifact =
        parse_artifact(include_str!("../../tests/golden/summary-artifact.json")).unwrap();
    artifact
        .summary
        .sections
        .retain(|s| NEVER_DROP.contains(&s.id.as_str()));
    artifact.summary.sections.push(SummarySection {
        id: "custom_tail".into(),
        title: "Дополнительно".into(),
        role: SectionRole::Plain,
        items: vec![SummaryItem {
            text: "я".repeat(MAX_JSON_BYTES + 1024),
            role: SectionRole::Plain,
            task: None,
            source_turns: Vec::new(),
            confidence: None,
            confidence_note: None,
        }],
    });
    artifact.enforce_caps().unwrap();
    assert!(artifact
        .summary
        .sections
        .iter()
        .all(|s| s.id != "custom_tail"));
}
