use crate::preset::{self, Detail};
use crate::text::{Language, Transcript, Utterance};

use super::tests::{ev, utt};
use super::*;

#[test]
fn synthesis_interleaves_quarters_to_prevent_q1_head_starvation() {
    let preset = preset::get("meeting").unwrap();
    let utterances: Vec<Utterance> = (0..40)
        .map(|i| utt(i as f64, "Анна", &format!("Утверждаем пункт плана {i}")))
        .collect();
    let transcript = Transcript {
        utterances: utterances.clone(),
    };
    let events: Vec<_> = (0..40)
        .map(|i| {
            ev(
                i / 10,
                if i % 2 == 0 {
                    EventKind::Agreed
                } else {
                    EventKind::FactOrStatus
                },
                None,
                &format!(
                    "Уникальный тезис номер {i} про модуль компонента {}",
                    i * 13
                ),
                None,
                vec![i],
            )
        })
        .collect();
    let plan = reconcile_map_events(events, &transcript, preset);
    let synth = build_synthesis(preset, &plan, &utterances, Language::Ru, Detail::Normal).unwrap();
    assert!(!synth.user.contains("Q1)") && !synth.user.contains("Q4)"));
    assert!(synth.user.contains("### decisions") && synth.user.contains("### brief"));

    let turn_tags = |section_header: &str| -> Vec<usize> {
        let sec = synth.user.split(section_header).nth(1).unwrap();
        let body = sec.split("### ").next().unwrap();
        body.lines()
            .filter(|l| l.starts_with("[E"))
            .filter_map(|l| {
                l.split(") ")
                    .next()?
                    .rsplit('#')
                    .next()?
                    .parse::<usize>()
                    .ok()
            })
            .collect()
    };
    for header in ["### decisions\n", "### brief\n"] {
        let turns = turn_tags(header);
        for q in 0..4 {
            let (lo, hi) = (q * 10, (q + 1) * 10);
            assert!(
                turns.iter().any(|&t| t >= lo && t < hi),
                "{header} Q{q}: {turns:?}"
            );
        }
        assert!(
            turns.windows(2).all(|w| w[0] <= w[1]),
            "{header}: {turns:?}"
        );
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
        ev(
            0,
            EventKind::Agreed,
            Some("decisions"),
            "Перенести релиз на следующий цикл",
            None,
            vec![0],
        ),
        MapEvent {
            assignee: Some("Борис".into()),
            due: Some("сейчас".into()),
            ..ev(
                0,
                EventKind::Task,
                Some("tasks"),
                "Проверить нагрузочный контур",
                Some("Борис"),
                vec![1],
            )
        },
    ];
    let plan = reconcile_map_events(events, &transcript, preset);
    let idea = plan.events.iter().find(|e| e.turns == vec![0]).unwrap();
    assert_eq!(idea.kind, EventKind::Proposal);
    assert_ne!(idea.section_id, "decisions");

    let task = plan.events.iter().find(|e| e.turns == vec![1]).unwrap();
    assert_eq!(task.kind, EventKind::Task);
    assert_eq!(task.due, None);
}

#[test]
fn action_and_narrative_only_presets_pass_structured_pipeline_and_grounding() {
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
        let raw_map =
            serde_json::json!({"topics": ["Шлюз уведомлений"], "events": map_events}).to_string();
        let parsed_map = parse_map_response_salvaged(&raw_map, 0, 0, 3, 3).unwrap();
        let plan = reconcile_map_events(parsed_map.events, &transcript, p);

        let active_narr = active_narrative_sections(p, &plan);
        let synth_g = synthesis_grammar_for(p, Detail::Normal, 30_000, &active_narr).unwrap();
        assert_eq!(synth_g.contains("\\\"decisions\\\":"), expect_action);
        let _ = build_synthesis(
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
        let merged = merge_synthesis(
            p,
            Language::Ru,
            &plan,
            &transcript.utterances,
            &serde_json::Value::Object(root).to_string(),
        )
        .unwrap();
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
        vec![ev(
            0,
            EventKind::Proposal,
            Some("brief"),
            "Ввести дополнительный шаблон согласования",
            Some("Иван"),
            vec![0],
        )],
        &transcript,
        preset,
    );
    assert_eq!(plan.events[0].kind, EventKind::Proposal);
    assert_ne!(plan.events[0].section_id, "decisions");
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
        assert!(grammar.contains(expected), "{expected}");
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
    for e in &plan.events {
        assert!(e.section_id != "decisions" && e.section_id != "tasks");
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
        vec![ev(
            0,
            EventKind::ExternalExample,
            None,
            "Внешний учебный кейс архитектуры",
            Some("Анна"),
            vec![1],
        )],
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
fn self_correction_inside_and_after_cited_turns_and_prohibition_rules_work() {
    let preset = preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            utt(0.0, "Анна", "Давай поставим срок до пятницы по карточке."),
            utt(
                1.0,
                "Анна",
                "А, она и стоит в плане до пятницы, всё уже есть.",
            ),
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
    let make_card_task = |turns: Vec<usize>| MapEvent {
        assignee: Some("Анна".into()),
        due: Some("до пятницы".into()),
        ..ev(
            0,
            EventKind::Task,
            Some("tasks"),
            "Поставить срок до пятницы по карточке",
            Some("Анна"),
            turns,
        )
    };
    let tail_plan = reconcile_map_events(vec![make_card_task(vec![0])], &transcript, preset);
    let tail_ev = &tail_plan.events[0];
    assert_eq!(tail_ev.kind, EventKind::ExistingStatus);
    assert_eq!(
        (tail_ev.assignee.as_deref(), tail_ev.due.as_deref()),
        (None, None)
    );
    assert_ne!(tail_ev.section_id, "tasks");

    let plan = reconcile_map_events(
        vec![
            make_card_task(vec![0, 1]),
            ev(
                0,
                EventKind::Agreed,
                Some("decisions"),
                "Не менять и не переписывать платформу сейчас",
                Some("Борис"),
                vec![2],
            ),
            ev(
                0,
                EventKind::Agreed,
                Some("decisions"),
                "Направлять запросы через дежурного без прямых мелких правок",
                Some("Анна"),
                vec![3],
            ),
        ],
        &transcript,
        preset,
    );
    let status_ev = plan.events.iter().find(|e| e.turns == vec![0, 1]).unwrap();
    assert_eq!(status_ev.kind, EventKind::ExistingStatus);
    assert_eq!(
        (status_ev.assignee.as_deref(), status_ev.due.as_deref()),
        (None, None)
    );
    assert_eq!(
        plan.events
            .iter()
            .filter(|e| e.kind == EventKind::Agreed)
            .count(),
        2
    );
}

#[test]
fn reconcile_preserves_question_and_task_gates_strictly_by_turn_scope() {
    let preset = preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            utt(0.0, "Анна", "Предлагаю перенести демо на четверг."),
            utt(1.0, "Борис", "Да."),
            utt(2.0, "Борис", "Но лучше оставим на пятницу."),
            utt(3.0, "Вера", "Почему отменили миграцию сервиса?"),
            utt(4.0, "Спикер 1", "Коллеги, я сверстаю отчёт для Ивана."),
            utt(5.0, "Дмитрий", "Дмитрий проверит логи."),
        ],
    };
    let plan = reconcile_map_events(
        vec![
            ev(
                0,
                EventKind::Proposal,
                Some("decisions"),
                "Перенести демо на четверг",
                Some("Анна"),
                vec![0],
            ),
            ev(
                0,
                EventKind::Question,
                Some("questions"),
                "Почему отменили миграцию сервиса?",
                Some("Вера"),
                vec![3],
            ),
            MapEvent {
                assignee: Some("Дмитрий".into()),
                ..ev(
                    0,
                    EventKind::Task,
                    Some("tasks"),
                    "Сверстать отчёт",
                    Some("Спикер 1"),
                    vec![4],
                )
            },
            MapEvent {
                assignee: Some("Команда".into()),
                ..ev(
                    0,
                    EventKind::Task,
                    Some("tasks"),
                    "Проверить логи",
                    Some("Дмитрий"),
                    vec![5],
                )
            },
        ],
        &transcript,
        preset,
    );
    assert_eq!(
        plan.events
            .iter()
            .find(|e| e.turns == vec![0])
            .unwrap()
            .kind,
        EventKind::Proposal
    );
    assert_eq!(
        plan.events
            .iter()
            .find(|e| e.turns == vec![3])
            .unwrap()
            .kind,
        EventKind::Question
    );
    let task_leak = plan.events.iter().find(|e| e.turns == vec![4]).unwrap();
    assert_eq!(
        (task_leak.kind, task_leak.assignee.as_deref()),
        (EventKind::Task, None)
    );
    assert_eq!(
        plan.events
            .iter()
            .find(|e| e.turns == vec![5])
            .unwrap()
            .assignee,
        None
    );
}

#[test]
fn cross_chunk_status_quo_revert_cancels_earlier_change_and_keeps_revert_event() {
    let preset = preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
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
        ],
    };
    let plan = reconcile_map_events(
        vec![
            ev(
                0,
                EventKind::Agreed,
                Some("decisions"),
                "Перенести разбор инцидентов на понедельник",
                Some("Анна"),
                vec![0],
            ),
            ev(
                0,
                EventKind::Question,
                Some("questions"),
                "Есть ли уточнения по графику?",
                Some("Борис"),
                vec![1],
            ),
            ev(
                1,
                EventKind::FactOrStatus,
                Some("brief"),
                "Оставить разбор инцидентов в пятницу",
                Some("Анна"),
                vec![3],
            ),
        ],
        &transcript,
        preset,
    );
    assert!(plan
        .events
        .iter()
        .all(|e| e.turns != vec![0] && e.turns != vec![1]));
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
    let plan = reconcile_map_events(
        vec![
            ev(
                0,
                EventKind::Proposal,
                Some("questions"),
                "Перейти на новый формат отчётов",
                Some("Анна"),
                vec![0],
            ),
            ev(
                1,
                EventKind::Agreed,
                Some("decisions"),
                "Перейти на новый формат отчётов",
                Some("Борис"),
                vec![1],
            ),
            MapEvent {
                assignee: Some("Вера".into()),
                due: Some("до пятницы".into()),
                ..ev(
                    1,
                    EventKind::Task,
                    Some("tasks"),
                    "Сделать интеграцию если наладим стенд",
                    Some("Вера"),
                    vec![2],
                )
            },
        ],
        &transcript,
        preset,
    );
    assert_eq!(
        plan.events
            .iter()
            .find(|e| e.summary.contains("формат"))
            .unwrap()
            .kind,
        EventKind::Agreed
    );
    let cond = plan
        .events
        .iter()
        .find(|e| e.summary.contains("интеграцию"))
        .unwrap();
    assert_eq!(cond.kind, EventKind::Proposal);
    assert_eq!(
        (cond.due.as_deref(), cond.assignee.as_deref()),
        (None, None)
    );
}
