use crate::preset::{self, Detail};
use crate::text::{Language, Transcript, Utterance};

use super::*;

fn utt(start: f64, speaker: &str, text: &str) -> Utterance {
    Utterance {
        start,
        end: start + 1.0,
        speaker: speaker.to_owned(),
        text: text.to_owned(),
    }
}

#[test]
fn synthesis_interleaves_quarters_to_prevent_q1_head_starvation() {
    let preset = preset::get("meeting").unwrap();
    let utterances: Vec<Utterance> = (0..40)
        .map(|i| utt(i as f64, "Анна", &format!("Утверждаем пункт плана {}", i)))
        .collect();
    let transcript = Transcript {
        utterances: utterances.clone(),
    };
    let mut events = Vec::new();
    for i in 0..40 {
        events.push(MapEvent {
            chunk_index: i / 10,
            kind: if i % 2 == 0 {
                EventKind::Agreed
            } else {
                EventKind::FactOrStatus
            },
            section_id: None,
            summary: format!(
                "Уникальный тезис номер {i} про модуль компонента {}",
                i * 13
            ),
            speaker: None,
            assignee: None,
            due: None,
            condition: None,
            turns: vec![i],
        });
    }
    let plan = reconcile_map_events(Vec::new(), events, &transcript, preset);
    let call_a = build_synthesis_call_a(preset, &plan, &utterances, Language::Ru).unwrap();
    let q_tags_a: Vec<usize> = call_a
        .user
        .lines()
        .filter(|l| l.starts_with("[E"))
        .filter_map(|l| {
            [("Q1)", 1usize), ("Q2)", 2), ("Q3)", 3), ("Q4)", 4)]
                .into_iter()
                .find_map(|(tag, q)| l.contains(tag).then_some(q))
        })
        .collect();
    for q in 1..=4 {
        assert!(
            q_tags_a.contains(&q),
            "Call 3A пропустил Q{q}: {q_tags_a:?}"
        );
    }
    assert!(
        q_tags_a.windows(2).all(|w| w[0] <= w[1]),
        "Call 3A должен идти хронологически: {q_tags_a:?}"
    );

    let call_b =
        build_synthesis_call_b(preset, &plan, &utterances, Language::Ru, Detail::Normal).unwrap();
    assert!(call_b.user.contains("### brief"));
    let q_tags_b: Vec<usize> = call_b
        .user
        .lines()
        .filter(|l| l.starts_with("[E"))
        .filter_map(|l| {
            [("Q1)", 1usize), ("Q2)", 2), ("Q3)", 3), ("Q4)", 4)]
                .into_iter()
                .find_map(|(tag, q)| l.contains(tag).then_some(q))
        })
        .collect();
    for q in 1..=4 {
        assert!(
            q_tags_b.contains(&q),
            "Call 3B пропустил Q{q}: {q_tags_b:?}"
        );
    }
    assert!(
        q_tags_b.windows(2).all(|w| w[0] <= w[1]),
        "Call 3B должен идти хронологически: {q_tags_b:?}"
    );
}

#[test]
fn bounded_list_uses_right_factored_optionals_without_flat_branches() {
    let exact_0_0 = super::grammar::bounded_list("X", 0, 0);
    let exact_0_3 = super::grammar::bounded_list("X", 0, 3);
    let exact_1_4 = super::grammar::bounded_list("X", 1, 4);
    let exact_2_4 = super::grammar::bounded_list("X", 2, 4);

    assert_eq!(exact_0_0, "\"[]\"");
    assert_eq!(exact_0_3, "\"[\" (X (\",\" X (\",\" X)?)?)? \"]\"");
    assert_eq!(exact_1_4, "\"[\" X (\",\" X (\",\" X (\",\" X)?)?)? \"]\"");
    assert_eq!(exact_2_4, "\"[\" X \",\" X (\",\" X (\",\" X)?)? \"]\"");
    for g in [&exact_0_0, &exact_0_3, &exact_1_4, &exact_2_4] {
        assert!(!g.contains(" | "), "не должно быть веток перебора: {g}");
    }
}

#[test]
fn reconcile_downgrades_rejected_agreements_and_strips_filler_deadlines() {
    let preset = preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            utt(
                0.0,
                "Анна",
                "Пока не согласовали перенос релиза, оставим идеей.",
            ),
            utt(1.0, "Борис", "Проверим нагрузочный контур."),
        ],
    };
    let events = vec![
        MapEvent {
            chunk_index: 0,
            kind: EventKind::Agreed,
            section_id: Some("decisions".into()),
            summary: "Перенести релиз на следующий цикл".into(),
            speaker: None,
            assignee: None,
            due: None,
            condition: None,
            turns: vec![0],
        },
        MapEvent {
            chunk_index: 0,
            kind: EventKind::Task,
            section_id: Some("tasks".into()),
            summary: "Проверить нагрузочный контур".into(),
            speaker: Some("Борис".into()),
            assignee: Some("Борис".into()),
            due: Some("сейчас".into()),
            condition: None,
            turns: vec![1],
        },
    ];
    let plan = reconcile_map_events(Vec::new(), events, &transcript, preset);
    let idea = plan
        .events
        .iter()
        .find(|e| e.turns == vec![0])
        .expect("предложение сохраняется");
    assert_eq!(idea.kind, EventKind::Proposal);
    assert_ne!(idea.section_id, "decisions");

    let task = plan
        .events
        .iter()
        .find(|e| e.turns == vec![1])
        .expect("задача сохраняется");
    assert_eq!(task.kind, EventKind::Task);
    assert_eq!(task.due, None);
}

#[test]
fn all_10_presets_pass_structured_pipeline_and_grounding() {
    assert_eq!(preset::PRESETS.len(), 10);
    let expected = [
        "meeting",
        "scrum",
        "legal",
        "lecture",
        "psychology",
        "personal",
        "universal",
        "spin",
        "star",
        "soap",
    ];
    for id in expected {
        assert!(preset::get(id).is_some(), "отсутствует пресет {id}");
    }

    let transcript = Transcript {
        utterances: vec![
            utt(
                0.0,
                "Анна",
                "Решили переключить шлюз уведомлений на резервный контур.",
            ),
            utt(
                1.0,
                "Борис",
                "Беру на себя обновление конфигурации шлюза до пятницы.",
            ),
            utt(
                2.0,
                "Анна",
                "Команда завершила базовую миграцию таблиц на стенде.",
            ),
            utt(
                3.0,
                "Борис",
                "Остаётся открытым вопрос совместимости старых клиентов.",
            ),
        ],
    };
    let chunk = crate::chunk::Chunk {
        start: 0,
        end: transcript.utterances.len(),
    };
    let mut scorer = crate::NoReranker;

    for p in &preset::PRESETS {
        let map_p = build_json_map(
            p,
            &transcript,
            chunk,
            Language::Ru,
            1,
            8,
            "0123456789abcdef0123456789abcdef",
        );
        assert!(!map_p.user.is_empty());

        let has_decision = p
            .sections
            .iter()
            .any(|s| s.role == crate::preset::SectionRole::Decision);
        let has_task = p
            .sections
            .iter()
            .any(|s| s.role == crate::preset::SectionRole::Task);

        let dec_sec = p
            .sections
            .iter()
            .find(|s| s.role == crate::preset::SectionRole::Decision)
            .map(|s| s.id.as_ref());
        let task_sec = p
            .sections
            .iter()
            .find(|s| s.role == crate::preset::SectionRole::Task)
            .map(|s| s.id.as_ref());
        let status_sec = p
            .sections
            .iter()
            .find(|s| {
                matches!(
                    s.role,
                    crate::preset::SectionRole::Plain | crate::preset::SectionRole::Status
                )
            })
            .map(|s| s.id.as_ref())
            .expect("у каждого пресета есть обзорный или статусный раздел");

        let mut map_events = vec![
            serde_json::json!({
                "kind": "fact_or_status",
                "section_id": status_sec,
                "summary": "Завершена базовая миграция таблиц на стенде",
                "speaker": "Анна",
                "assignee": null,
                "due": null,
                "condition": null,
                "turns": [2]
            }),
            serde_json::json!({
                "kind": "question",
                "section_id": status_sec,
                "summary": "Совместимость старых клиентов требует проверки",
                "speaker": "Борис",
                "assignee": null,
                "due": null,
                "condition": null,
                "turns": [3]
            }),
        ];
        if let Some(id) = dec_sec {
            map_events.push(serde_json::json!({
                "kind": "agreed",
                "section_id": id,
                "summary": "Переключить шлюз уведомлений на резервный контур",
                "speaker": "Анна",
                "assignee": null,
                "due": null,
                "condition": null,
                "turns": [0]
            }));
        }
        if let Some(id) = task_sec {
            map_events.push(serde_json::json!({
                "kind": "task",
                "section_id": id,
                "summary": "Обновить конфигурацию шлюза",
                "speaker": "Борис",
                "assignee": "Борис",
                "due": "до пятницы",
                "condition": null,
                "turns": [1]
            }));
        }
        let raw_map = serde_json::json!({
            "topics": ["Шлюз уведомлений"],
            "events": map_events
        })
        .to_string();
        let parsed_map = parse_map_response_salvaged(&raw_map, 0, 0, 4, 4).unwrap();
        let plan = reconcile_map_events(parsed_map.topics, parsed_map.events, &transcript, p);

        let call_a = build_synthesis_call_a(p, &plan, &transcript.utterances, Language::Ru);
        assert_eq!(call_a.is_some(), has_decision || has_task, "{}", p.id);
        let raw_a = call_a.map(|_| {
            let decisions: Vec<_> = plan
                .events
                .iter()
                .filter(|e| e.kind == EventKind::Agreed)
                .map(|e| {
                    serde_json::json!({
                        "section_id": e.section_id,
                        "text": e.summary,
                        "condition": null,
                        "event_refs": [e.event_id]
                    })
                })
                .collect();
            let tasks: Vec<_> = plan
                .events
                .iter()
                .filter(|e| e.kind == EventKind::Task)
                .map(|e| {
                    serde_json::json!({
                        "section_id": e.section_id,
                        "action": e.summary,
                        "who": e.assignee,
                        "due": e.due,
                        "event_refs": [e.event_id]
                    })
                })
                .collect();
            serde_json::json!({"decisions": decisions, "tasks": tasks}).to_string()
        });

        let call_b = build_synthesis_call_b(
            p,
            &plan,
            &transcript.utterances,
            Language::Ru,
            Detail::Normal,
        );
        let raw_b = call_b.map(|_| {
            let fact = plan
                .events
                .iter()
                .find(|e| e.kind == EventKind::FactOrStatus)
                .unwrap();
            serde_json::json!({
                "sections": [{
                    "section_id": status_sec,
                    "items": [{
                        "text": fact.summary,
                        "event_refs": [fact.event_id]
                    }]
                }]
            })
            .to_string()
        });

        let merged =
            merge_synthesis_outputs(p, Language::Ru, &plan, raw_a.as_deref(), raw_b.as_deref())
                .expect("синтез пресета должен собраться");
        let grounded = crate::grounding::ground(
            &merged,
            &transcript,
            p,
            Detail::Normal,
            Language::Ru,
            &mut scorer,
        );
        assert!(
            grounded.sections.iter().any(|s| !s.items.is_empty()),
            "пустой итог для пресета {}",
            p.id
        );
    }
}

#[test]
fn proposal_with_internal_decision_cue_does_not_self_promote() {
    let preset = preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            utt(
                0.0,
                "Иван",
                "Мы раньше это согласовали, но лучше завести ещё один шаблон согласования.",
            ),
            utt(1.0, "Борис", "Посмотрим позже, пока не ясно."),
        ],
    };
    let plan = reconcile_map_events(
        Vec::new(),
        vec![MapEvent {
            chunk_index: 0,
            kind: EventKind::Proposal,
            section_id: Some("brief".into()),
            summary: "Ввести дополнительный шаблон согласования".into(),
            speaker: Some("Иван".into()),
            assignee: None,
            due: None,
            condition: None,
            turns: vec![0],
        }],
        &transcript,
        preset,
    );
    assert_eq!(plan.events[0].kind, EventKind::Proposal);
    assert_ne!(plan.events[0].section_id, "decisions");
}

#[test]
fn task_with_already_active_status_followup_demotes_to_fact() {
    let preset = preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            utt(
                0.0,
                "Сергей",
                "Нужно поставить карточку по задаче до пятницы.",
            ),
            utt(
                1.0,
                "Сергей",
                "А, она и стоит в плане до пятницы, всё уже работает.",
            ),
        ],
    };
    let plan = reconcile_map_events(
        Vec::new(),
        vec![MapEvent {
            chunk_index: 0,
            kind: EventKind::Task,
            section_id: Some("tasks".into()),
            summary: "Поставить карточку по задаче".into(),
            speaker: Some("Сергей".into()),
            assignee: Some("Сергей".into()),
            due: Some("до пятницы".into()),
            condition: None,
            turns: vec![0],
        }],
        &transcript,
        preset,
    );
    assert_eq!(plan.events[0].kind, EventKind::ExistingStatus);
    assert_eq!(plan.events[0].assignee, None);
    assert_eq!(plan.events[0].due, None);
    assert_ne!(plan.events[0].section_id, "tasks");
}

#[test]
fn eleven_modalities_grammar_routing_and_synthesis_filtering() {
    let meeting = preset::get("meeting").unwrap();
    let lecture = preset::get("lecture").unwrap();
    let grammar = json_map_grammar(meeting, 0, 6);
    for expected in [
        "\\\"existing_status\\\"",
        "\\\"external_example\\\"",
        "\\\"wish_or_complaint\\\"",
    ] {
        assert!(grammar.contains(expected), "в GBNF нет {expected}");
    }

    let raw = r#"{
        "topics": ["Обзор"],
        "events": [
            {"kind":"existing_status","section_id":"decisions","summary":"Мониторинг уже включён по умолчанию","speaker":"Анна","assignee":null,"due":null,"condition":null,"turns":[0]},
            {"kind":"external_example","section_id":"tasks","summary":"Чужой кейс из доклада конференции","speaker":"Анна","assignee":"Борис","due":"до пятницы","condition":null,"turns":[1]},
            {"kind":"wish_or_complaint","section_id":"decisions","summary":"Хорошо бы ускорить ночную сборку","speaker":"Борис","assignee":null,"due":null,"condition":null,"turns":[2]}
        ]
    }"#;
    let utterances = vec![
        utt(0.0, "Анна", "Мониторинг уже включён по умолчанию."),
        utt(1.0, "Анна", "В докладе другой компании делали иначе."),
        utt(2.0, "Борис", "Хорошо бы ускорить ночную сборку."),
    ];
    let parsed = parse_map_response_salvaged(raw, 0, 0, 3, utterances.len()).unwrap();
    assert_eq!(parsed.events.len(), 3);
    let transcript = Transcript {
        utterances: utterances.clone(),
    };
    let plan = reconcile_map_events(parsed.topics, parsed.events, &transcript, meeting);
    for ev in &plan.events {
        assert_ne!(ev.section_id, "decisions");
        assert_ne!(ev.section_id, "tasks");
    }

    let call_a = build_synthesis_call_a(meeting, &plan, &utterances, Language::Ru).unwrap();
    assert!(!call_a.user.contains("Чужой кейс"));
    assert!(!call_a.user.contains("Мониторинг уже включён"));

    let call_b_meeting =
        build_synthesis_call_b(meeting, &plan, &utterances, Language::Ru, Detail::Normal).unwrap();
    assert!(!call_b_meeting.user.contains("Чужой кейс"));
    assert!(call_b_meeting.user.contains("Мониторинг уже включён"));
    assert!(call_b_meeting.user.contains("Хорошо бы ускорить"));

    let plan_lecture = reconcile_map_events(
        Vec::new(),
        vec![MapEvent {
            chunk_index: 0,
            kind: EventKind::ExternalExample,
            section_id: None,
            summary: "Внешний учебный кейс архитектуры".into(),
            speaker: Some("Анна".into()),
            assignee: None,
            due: None,
            condition: None,
            turns: vec![1],
        }],
        &transcript,
        lecture,
    );
    let call_b_lecture = build_synthesis_call_b(
        lecture,
        &plan_lecture,
        &utterances,
        Language::Ru,
        Detail::Normal,
    )
    .unwrap();
    assert!(call_b_lecture.user.contains("Внешний учебный кейс"));
}

#[test]
fn self_correction_inside_cited_turns_and_positive_prohibition_rules_work() {
    let preset = preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            utt(0.0, "Анна", "Давай поставим срок до пятницы по карточке."),
            utt(1.0, "Анна", "А, она и стоит до пятницы, всё уже есть."),
            utt(
                2.0,
                "Борис",
                "Договорились, платформу сейчас не меняем и переписывать не будем.",
            ),
            utt(
                3.0,
                "Анна",
                "Мелкие правки напрямую не принимаем, всё идёт через дежурного.",
            ),
        ],
    };
    let plan = reconcile_map_events(
        Vec::new(),
        vec![
            MapEvent {
                chunk_index: 0,
                kind: EventKind::Task,
                section_id: Some("tasks".into()),
                summary: "Поставить срок до пятницы по карточке".into(),
                speaker: Some("Анна".into()),
                assignee: Some("Анна".into()),
                due: Some("до пятницы".into()),
                condition: None,
                turns: vec![0, 1],
            },
            MapEvent {
                chunk_index: 0,
                kind: EventKind::Agreed,
                section_id: Some("decisions".into()),
                summary: "Не менять и не переписывать платформу сейчас".into(),
                speaker: Some("Борис".into()),
                assignee: None,
                due: None,
                condition: None,
                turns: vec![2],
            },
            MapEvent {
                chunk_index: 0,
                kind: EventKind::Agreed,
                section_id: Some("decisions".into()),
                summary: "Направлять запросы через дежурного без прямых мелких правок".into(),
                speaker: Some("Анна".into()),
                assignee: None,
                due: None,
                condition: None,
                turns: vec![3],
            },
        ],
        &transcript,
        preset,
    );
    let self_corr = plan
        .events
        .iter()
        .find(|e| e.turns == vec![0, 1])
        .expect("самопоправка");
    assert_eq!(self_corr.kind, EventKind::ExistingStatus);
    assert_eq!(self_corr.assignee, None);
    assert_eq!(self_corr.due, None);

    let neg_rules: Vec<_> = plan
        .events
        .iter()
        .filter(|e| e.kind == EventKind::Agreed)
        .collect();
    assert_eq!(
        neg_rules.len(),
        2,
        "позитивные запреты не должны сбрасываться в proposal: {:?}",
        plan.events
    );
}
