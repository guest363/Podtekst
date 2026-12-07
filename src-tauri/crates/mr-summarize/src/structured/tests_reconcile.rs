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
    let plan = reconcile_map_events(events, &transcript, preset);
    let synth = build_synthesis(preset, &plan, &utterances, Language::Ru, Detail::Normal).unwrap();
    assert!(!synth.user.contains("Q1)") && !synth.user.contains("Q4)"));
    assert!(synth.user.contains("### decisions"));
    assert!(synth.user.contains("### brief"));
    let turn_tags = |section_header: &str| -> Vec<usize> {
        let sec = synth.user.split(section_header).nth(1).unwrap();
        let body = sec.split("### ").next().unwrap();
        body.lines()
            .filter(|l| l.starts_with("[E"))
            .filter_map(|l| {
                let meta = l.split(") ").next()?;
                meta.rsplit('#').next()?.parse::<usize>().ok()
            })
            .collect()
    };
    let dec_turns = turn_tags("### decisions\n");
    for q in 0..4 {
        let lo = q * 10;
        let hi = lo + 10;
        assert!(
            dec_turns.iter().any(|&t| t >= lo && t < hi),
            "decisions пропустил четверть {q}: {dec_turns:?}"
        );
    }
    assert!(
        dec_turns.windows(2).all(|w| w[0] <= w[1]),
        "decisions должны идти хронологически: {dec_turns:?}"
    );
    let brief_turns = turn_tags("### brief\n");
    for q in 0..4 {
        let lo = q * 10;
        let hi = lo + 10;
        assert!(
            brief_turns.iter().any(|&t| t >= lo && t < hi),
            "brief пропустил четверть {q}: {brief_turns:?}"
        );
    }
    assert!(
        brief_turns.windows(2).all(|w| w[0] <= w[1]),
        "brief должен идти хронологически: {brief_turns:?}"
    );
}

#[test]
fn bounded_list_uses_right_factored_optionals_without_flat_branches() {
    assert_eq!(super::grammar::bounded_list("X", 0, 0), "\"[]\"");
    for (min_n, max_n) in [(0, 3), (1, 4), (2, 4)] {
        let g = super::grammar::bounded_list("X", min_n, max_n);
        assert!(g.starts_with("\"[\""));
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
    let plan = reconcile_map_events(events, &transcript, preset);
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
fn action_and_narrative_only_presets_pass_structured_pipeline_and_grounding() {
    assert_eq!(preset::PRESETS.len(), 10);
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
        ],
    };
    let chunk = crate::chunk::Chunk {
        start: 0,
        end: transcript.utterances.len(),
    };
    let mut scorer = crate::NoReranker;

    for (id, expect_action, status_sec) in [("meeting", true, "brief"), ("lecture", false, "topic")]
    {
        let p = preset::get(id).unwrap();
        let map_p = build_json_map(
            p,
            &transcript,
            chunk,
            Language::Ru,
            8,
            "0123456789abcdef0123456789abcdef",
        );
        assert!(!map_p.user.is_empty());

        let mut map_events = vec![serde_json::json!({
            "kind": "fact_or_status",
            "section_id": status_sec,
            "summary": "Завершена базовая миграция таблиц на стенде",
            "speaker": "Анна",
            "assignee": null,
            "due": null,
            "condition": null,
            "turns": [2]
        })];
        if expect_action {
            map_events.push(serde_json::json!({
                "kind": "agreed",
                "section_id": "decisions",
                "summary": "Переключить шлюз уведомлений на резервный контур",
                "speaker": "Анна",
                "assignee": null,
                "due": null,
                "condition": null,
                "turns": [0]
            }));
            map_events.push(serde_json::json!({
                "kind": "task",
                "section_id": "tasks",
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
        let parsed_map = parse_map_response_salvaged(&raw_map, 0, 0, 3, 3).unwrap();
        let plan = reconcile_map_events(parsed_map.events, &transcript, p);

        let active_narr = active_narrative_sections(p, &plan);
        let synth_g = synthesis_grammar_for(p, Detail::Normal, 30_000, &active_narr).unwrap();
        assert_eq!(synth_g.contains("\\\"decisions\\\":"), expect_action);
        let _synth_p = build_synthesis(
            p,
            &plan,
            &transcript.utterances,
            Language::Ru,
            Detail::Normal,
        )
        .unwrap();
        let fact = plan
            .events
            .iter()
            .find(|e| e.kind == EventKind::FactOrStatus)
            .unwrap();
        let mut root = serde_json::Map::new();
        if expect_action {
            let dec = plan
                .events
                .iter()
                .find(|e| e.kind == EventKind::Agreed)
                .unwrap();
            let task = plan
                .events
                .iter()
                .find(|e| e.kind == EventKind::Task)
                .unwrap();
            root.insert(
                "decisions".into(),
                serde_json::json!([{"section_id": "decisions", "text": dec.summary, "condition": null, "event_refs": [dec.event_id]}]),
            );
            root.insert(
                "tasks".into(),
                serde_json::json!([{"section_id": "tasks", "action": task.summary, "who": task.assignee, "due": task.due, "event_refs": [task.event_id]}]),
            );
        }
        root.insert(
            "sections".into(),
            serde_json::json!([{"section_id": status_sec, "items": [{"text": fact.summary, "event_refs": [fact.event_id]}]}]),
        );
        let raw_synth = serde_json::Value::Object(root).to_string();
        let merged =
            merge_synthesis(p, Language::Ru, &plan, &transcript.utterances, &raw_synth).unwrap();
        let grounded = crate::grounding::ground(
            &merged,
            &transcript,
            p,
            Detail::Normal,
            Language::Ru,
            &mut scorer,
        );
        assert!(grounded.sections.iter().any(|s| !s.items.is_empty()));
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
    let grammar = json_map_grammar(meeting, 6);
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
    let plan = reconcile_map_events(parsed.events, &transcript, meeting);
    for ev in &plan.events {
        assert_ne!(ev.section_id, "decisions");
        assert_ne!(ev.section_id, "tasks");
    }

    let synth_meeting =
        build_synthesis(meeting, &plan, &utterances, Language::Ru, Detail::Normal).unwrap();
    let dec_part = synth_meeting
        .user
        .split("### brief")
        .next()
        .unwrap_or(&synth_meeting.user);
    assert!(!dec_part.contains("Чужой кейс"));
    assert!(synth_meeting.user.contains("Мониторинг уже включён"));
    assert!(synth_meeting.user.contains("Хорошо бы ускорить"));

    let plan_lecture = reconcile_map_events(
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
    let synth_lecture = build_synthesis(
        lecture,
        &plan_lecture,
        &utterances,
        Language::Ru,
        Detail::Normal,
    )
    .unwrap();
    assert!(synth_lecture.user.contains("Внешний учебный кейс"));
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

#[test]
fn reconcile_preserves_question_and_task_gates_strictly_by_turn_scope() {
    let preset = preset::get("meeting").unwrap();
    let utterances = vec![
        utt(0.0, "Анна", "Предлагаю перенести демо на четверг."),
        utt(1.0, "Борис", "Да."),
        utt(2.0, "Борис", "Но лучше оставим на пятницу."),
        utt(3.0, "Вера", "Почему отменили миграцию сервиса?"),
        utt(4.0, "Спикер 1", "Коллеги, я сверстаю отчёт для Ивана."),
        utt(5.0, "Дмитрий", "Дмитрий проверит логи."),
    ];
    let transcript = Transcript { utterances };
    let events = vec![
        MapEvent {
            chunk_index: 0,
            kind: EventKind::Proposal,
            section_id: Some("decisions".into()),
            summary: "Перенести демо на четверг".into(),
            speaker: Some("Анна".into()),
            assignee: None,
            due: None,
            condition: None,
            turns: vec![0],
        },
        MapEvent {
            chunk_index: 0,
            kind: EventKind::Question,
            section_id: Some("questions".into()),
            summary: "Почему отменили миграцию сервиса?".into(),
            speaker: Some("Вера".into()),
            assignee: None,
            due: None,
            condition: None,
            turns: vec![3],
        },
        MapEvent {
            chunk_index: 0,
            kind: EventKind::Task,
            section_id: Some("tasks".into()),
            summary: "Сверстать отчёт".into(),
            speaker: Some("Спикер 1".into()),
            assignee: Some("Дмитрий".into()),
            due: None,
            condition: None,
            turns: vec![4],
        },
        MapEvent {
            chunk_index: 0,
            kind: EventKind::Task,
            section_id: Some("tasks".into()),
            summary: "Проверить логи".into(),
            speaker: Some("Дмитрий".into()),
            assignee: Some("Команда".into()),
            due: None,
            condition: None,
            turns: vec![5],
        },
    ];
    let plan = reconcile_map_events(events, &transcript, preset);
    let prop = plan.events.iter().find(|e| e.turns == vec![0]).unwrap();
    assert_eq!(prop.kind, EventKind::Proposal);
    let q = plan.events.iter().find(|e| e.turns == vec![3]).unwrap();
    assert_eq!(q.kind, EventKind::Question);
    let task_roster_leak = plan.events.iter().find(|e| e.turns == vec![4]).unwrap();
    assert_eq!(task_roster_leak.kind, EventKind::Task);
    assert_eq!(task_roster_leak.assignee, None);
    let task_generic = plan.events.iter().find(|e| e.turns == vec![5]).unwrap();
    assert_eq!(task_generic.assignee, None);
}

#[test]
fn cross_chunk_status_quo_revert_cancels_earlier_change_and_keeps_revert_event() {
    let preset = preset::get("meeting").unwrap();
    let utterances = vec![
        utt(
            0.0,
            "Анна",
            "Договорились переносить разбор инцидентов на понедельник.",
        ),
        utt(1.0, "Борис", "Есть ли уточнения по графику?"),
        utt(2.0, "Вера", "Уточнения нет."),
        utt(
            3.0,
            "Анна",
            "Разбор инцидентов оставляем в пятницу, как раньше.",
        ),
    ];
    let transcript = Transcript { utterances };
    let events = vec![
        MapEvent {
            chunk_index: 0,
            kind: EventKind::Agreed,
            section_id: Some("decisions".into()),
            summary: "Перенести разбор инцидентов на понедельник".into(),
            speaker: Some("Анна".into()),
            assignee: None,
            due: None,
            condition: None,
            turns: vec![0],
        },
        MapEvent {
            chunk_index: 0,
            kind: EventKind::Question,
            section_id: Some("questions".into()),
            summary: "Есть ли уточнения по графику?".into(),
            speaker: Some("Борис".into()),
            assignee: None,
            due: None,
            condition: None,
            turns: vec![1],
        },
        MapEvent {
            chunk_index: 1,
            kind: EventKind::FactOrStatus,
            section_id: Some("brief".into()),
            summary: "Оставить разбор инцидентов в пятницу".into(),
            speaker: Some("Анна".into()),
            assignee: None,
            due: None,
            condition: None,
            turns: vec![3],
        },
    ];
    let plan = reconcile_map_events(events, &transcript, preset);
    assert!(
        plan.events.iter().all(|e| e.turns != vec![0]),
        "{:?}",
        plan.events
    );
    assert!(
        plan.events.iter().all(|e| e.turns != vec![1]),
        "{:?}",
        plan.events
    );
    assert!(plan.events.iter().any(|e| e.turns == vec![3]));
    assert!(plan.cancelled.iter().any(|e| e.turns == vec![0]));
}

#[test]
fn reconcile_upgrades_proposal_to_agreed_on_dedup_and_clears_due_on_conditional_readiness() {
    let preset = preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            utt(0.0, "Анна", "Предлагаю перейти на новый формат отчётов."),
            utt(
                1.0,
                "Борис",
                "Договорились, переходим на новый формат отчётов.",
            ),
            utt(
                2.0,
                "Вера",
                "Сделаю интеграцию до пятницы, если наладим стенд.",
            ),
        ],
    };
    let events = vec![
        MapEvent {
            chunk_index: 0,
            kind: EventKind::Proposal,
            section_id: Some("questions".into()),
            summary: "Перейти на новый формат отчётов".into(),
            speaker: Some("Анна".into()),
            assignee: None,
            due: None,
            condition: None,
            turns: vec![0],
        },
        MapEvent {
            chunk_index: 1,
            kind: EventKind::Agreed,
            section_id: Some("decisions".into()),
            summary: "Перейти на новый формат отчётов".into(),
            speaker: Some("Борис".into()),
            assignee: None,
            due: None,
            condition: None,
            turns: vec![1],
        },
        MapEvent {
            chunk_index: 1,
            kind: EventKind::Task,
            section_id: Some("tasks".into()),
            summary: "Сделать интеграцию если наладим стенд".into(),
            speaker: Some("Вера".into()),
            assignee: Some("Вера".into()),
            due: Some("до пятницы".into()),
            condition: None,
            turns: vec![2],
        },
    ];
    let plan = reconcile_map_events(events, &transcript, preset);
    let fmt_ev = plan
        .events
        .iter()
        .find(|e| e.summary.contains("формат"))
        .unwrap();
    assert_eq!(fmt_ev.kind, EventKind::Agreed);
    let cond_ev = plan
        .events
        .iter()
        .find(|e| e.summary.contains("интеграцию"))
        .unwrap();
    assert_eq!(cond_ev.kind, EventKind::Proposal);
    assert_eq!(cond_ev.due, None);
    assert_eq!(cond_ev.assignee, None);
}
