use std::borrow::Cow;

use crate::chunk::Chunk;
use crate::preset::{self, Detail, PresetKind, SectionRole, SectionSpec};
use crate::text::{Language, Transcript, Utterance};

use super::*;

pub(super) fn utt(start: f64, speaker: &str, text: &str) -> Utterance {
    Utterance {
        start,
        end: start + 1.0,
        speaker: speaker.to_owned(),
        text: text.to_owned(),
    }
}

pub(super) fn ev(
    chunk_index: usize,
    kind: EventKind,
    section_id: Option<&str>,
    summary: &str,
    speaker: Option<&str>,
    turns: Vec<usize>,
) -> MapEvent {
    MapEvent {
        chunk_index,
        kind,
        section_id: section_id.map(str::to_owned),
        summary: summary.to_owned(),
        speaker: speaker.map(str::to_owned),
        assignee: None,
        due: None,
        condition: None,
        turns,
    }
}

#[test]
fn gbnf_grammars_have_flat_strings_and_support_all_10_presets() {
    for p in &preset::PRESETS {
        let map_g = json_map_grammar(p, 8);
        assert!(
            map_g.contains("string ::= \"\\\"\" char* \"\\\"\""),
            "{}",
            p.id
        );
        assert!(!map_g.contains("char?"), "нельзя bounded char?: {}", p.id);
        assert!(!map_g.contains("ws ::="), "{}", p.id);
        assert!(map_g.contains("nl ::= \"\\n\"?"), "{}", p.id);
        assert!(map_g.contains("sp ::= \" \"?"), "{}", p.id);
        assert!(!map_g.contains("\\\"topics\\\":"), "{}", p.id);

        let narr_ids: Vec<&str> = p
            .sections
            .iter()
            .filter(|s| matches!(s.role, SectionRole::Plain | SectionRole::Status))
            .map(|s| s.id.as_ref())
            .collect();
        let non_q = narr_ids
            .iter()
            .filter(|&&id| !matches!(id, "questions" | "open_topics"))
            .count();
        if non_q > 1 {
            for sec_id in &narr_ids {
                assert!(map_g.contains(sec_id), "{}: {}", p.id, sec_id);
            }
        }

        let synth = synthesis_grammar_for(p, Detail::Normal, 30_000, &narr_ids)
            .expect("unified synthesis обязателен");
        assert!(synth.contains("string ::= \"\\\"\" char* \"\\\"\""));
        assert!(!synth.contains("char?") && !synth.contains("ws ::="));
        assert!(synth.contains("nl ::= \"\\n\"?"));
        assert!(synth.contains("event-ref ::= \"\\\"E\" [0-9] [0-9] \"\\\"\""));
        let ref_line = synth
            .lines()
            .find(|l| l.starts_with("ref-list ::="))
            .unwrap();
        assert!(
            !ref_line.contains(" | "),
            "нельзя перебор в ref-list: {ref_line}"
        );
        for sec_id in &narr_ids {
            assert!(synth.contains(sec_id), "{}: {}", p.id, sec_id);
        }
    }

    // Регресс: потеря закрывающей кавычки в литерале делала грамматику карты
    // невалидной — llama-server отклонял каждый запрос.
    let legal = preset::get("legal").unwrap();
    let g = crate::structured::grammar::json_map_grammar(legal, 18);
    assert!(
        g.contains("narr-sec ::= \"\\\"substance\\\"\" | \"\\\"parties\\\"\" | \"\\\"facts\\\"\" | \"\\\"norms\\\"\" | \"\\\"questions\\\"\""),
        "{g}"
    );
}

#[test]
fn custom_preset_and_prefix_stability_for_prompt_cache_work() {
    let mut custom = preset::get("meeting").unwrap().clone();
    custom.id = Cow::Borrowed("custom-audit");
    custom.kind = PresetKind::Custom;
    custom.sections = Cow::Owned(vec![
        SectionSpec {
            id: Cow::Borrowed("findings"),
            title_ru: Cow::Borrowed("Находки"),
            title_en: Cow::Borrowed("Findings"),
            hint: Cow::Borrowed("Факты и узкие места"),
            role: SectionRole::Status,
        },
        SectionSpec {
            id: Cow::Borrowed("actions"),
            title_ru: Cow::Borrowed("Действия"),
            title_en: Cow::Borrowed("Actions"),
            hint: Cow::Borrowed("Задачи"),
            role: SectionRole::Task,
        },
    ]);
    custom.prompt_version = Cow::Borrowed("custom-v1");
    assert!(synthesis_grammar_for(&custom, Detail::Normal, 10_000, &["findings"]).is_some());

    let transcript = Transcript {
        utterances: vec![
            utt(0.0, "Анна", "Приветствие в начале."),
            utt(1.0, "Борис", "Первая тема в чанке ноль."),
            utt(2.0, "Вера", "Анна сделает проверку кода."),
            utt(3.0, "Анна", "Да."),
            utt(4.0, "Вера", "Финальная заметка из последнего чанка."),
        ],
    };
    let nonce = map_nonce(&transcript);
    let p0 = build_json_map(
        &custom,
        &transcript,
        Chunk { start: 0, end: 2 },
        Language::Ru,
        8,
        &nonce,
    );
    let p1 = build_json_map(
        &custom,
        &transcript,
        Chunk { start: 2, end: 5 },
        Language::Ru,
        8,
        &nonce,
    );
    assert_eq!(p0.system, p1.system);
    assert_eq!(p0.nonce, p1.nonce);
    let marker = format!("<<<DATA_{}_BEGIN>>>", p0.nonce);
    assert_eq!(
        p0.user.split(&marker).next().unwrap(),
        p1.user.split(&marker).next().unwrap(),
        "префикс до DATA должен попадать в KV-кэш"
    );
    assert!(p1.user.contains("[КОНТЕКСТ ДО ФРАГМЕНТА"));
    assert!(p1.user.contains("[#3 | Анна]: Да."));
}

#[test]
fn truncation_salvage_and_reconcile_gate_proposals_preserve_conditions_and_resolve_refs() {
    let preset = preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            utt(0.0, "Анна", "Хорошо бы когда-нибудь переписать парсер."),
            utt(
                1.0,
                "Борис",
                "Решили вынести кэш в отдельный файл при условии лимита 512 МБ.",
            ),
            utt(2.0, "Вера", "Анна обновит схему к пятнице."),
            utt(3.0, "Анна", "Да, беру на себя."),
            utt(4.0, "Борис", "Предлагаю перенести демо на вторник."),
            utt(5.0, "Вера", "Перенос демо отменяем, оставляем четверг."),
        ],
    };
    // Имитация обрыва JSON по max_tokens на втором событии: первое должно спастись.
    let truncated_chunk0 = r#"{"topics":["Парсер"],"events":[{"kind":"proposal","section_id":"decisions","summary":"Хорошо бы переписать парсер (спикер=Анна) [E00]","speaker":"Анна","assignee":null,"due":"сейчас","condition":null,"turns":[0]},{"kind":"agreed","summary":"обрыв"#;
    let map0 = parse_map_response_salvaged(truncated_chunk0, 0, 0, 2, 6).unwrap();
    let mut mapped = map0.events;
    assert_eq!(mapped.len(), 1);
    assert_eq!(mapped[0].due, None);
    assert_eq!(mapped[0].speaker.as_deref(), Some("Анна"));
    assert_eq!(mapped[0].assignee, None);
    assert!(!mapped[0].summary.contains("спикер="));

    let chunk1_json = r#"{"topics":["Кэш и схема"],"events":[
        {"kind":"agreed","section_id":"decisions","summary":"Вынести кэш в отдельный файл","speaker":"Борис","assignee":"Борис","due":null,"condition":"лимит 512 МБ","turns":[1]},
        {"kind":"task","section_id":"tasks","summary":"Обновить схему","speaker":"Вера","assignee":"Анна","due":"к пятнице","condition":null,"turns":[2,3]},
        {"kind":"proposal","section_id":"decisions","summary":"Перенести демо на вторник","speaker":"Борис","assignee":null,"due":null,"condition":null,"turns":[4]},
        {"kind":"cancelled","section_id":"decisions","summary":"Перенести демо отменили","speaker":"Вера","assignee":null,"due":null,"condition":null,"turns":[5]}
    ]}"#;
    mapped.extend(
        parse_map_response_salvaged(chunk1_json, 1, 1, 6, 6)
            .unwrap()
            .events,
    );

    let plan = reconcile_map_events(mapped, &transcript, preset);
    assert!(plan
        .events
        .iter()
        .any(|e| e.kind == EventKind::ConditionalAgreement));
    assert!(!plan.events.iter().any(|e| e.summary.contains("вторник")));
    assert_eq!(
        plan.events
            .iter()
            .find(|e| e.summary.contains("переписать"))
            .map(|e| e.section_id.as_str()),
        Some("questions")
    );

    let synth_prompt = build_synthesis(
        preset,
        &plan,
        &transcript.utterances,
        Language::Ru,
        Detail::Normal,
    )
    .unwrap();
    assert!(synth_prompt.user.contains("[E00]") && synth_prompt.user.contains("отменено"));

    let id_of = |kind: EventKind| {
        plan.events
            .iter()
            .find(|e| e.kind == kind)
            .unwrap()
            .event_id
            .clone()
    };
    let (cond_id, task_id, prop_id) = (
        id_of(EventKind::ConditionalAgreement),
        id_of(EventKind::Task),
        id_of(EventKind::Proposal),
    );

    let raw_unified = format!(
        r#"{{"decisions":[{{"section_id":"decisions","text":"Вынести кэш в отдельный файл","condition":"лимит 512 МБ","event_refs":["{cond_id}"]}}],"tasks":[{{"section_id":"tasks","action":"Обновить схему","who":"Анна","due":"к пятнице","event_refs":["{task_id}"]}}],"sections":[{{"section_id":"brief","items":[{{"text":"План на Q2 по кэшу [E01]","event_refs":["{cond_id}"]}}]}},{{"section_id":"questions","items":[{{"text":"Идея переписать парсер в будущем","event_refs":["{prop_id}"]}}]}}]}}"#
    );
    let parsed = merge_synthesis(
        preset,
        Language::Ru,
        &plan,
        &transcript.utterances,
        &raw_unified,
    )
    .unwrap();
    let decisions = parsed
        .sections
        .iter()
        .find(|s| s.id == "decisions")
        .unwrap();
    assert!(decisions.items[0].text.contains("условие: лимит 512 МБ"));
    assert_eq!(decisions.items[0].evidence, vec![1]);

    let tasks = parsed.sections.iter().find(|s| s.id == "tasks").unwrap();
    assert_eq!(tasks.items[0].evidence, vec![2, 3]);
    assert_eq!(
        tasks.items[0].task.as_ref().unwrap().assignee.as_deref(),
        Some("Анна")
    );

    let brief = parsed.sections.iter().find(|s| s.id == "brief").unwrap();
    assert!(brief.items[0].text.contains("Q2") && !brief.items[0].text.contains("[E01]"));
    assert_eq!(parsed.parser_recovered, 0);

    let truncated_synth = format!(
        r#"{{"decisions":[{{"section_id":"decisions","text":"Вынести кэш","condition":null,"event_refs":["{cond_id}"]}}],"tasks":[],"sections":[{{"section_id":"brief","items":[{{"text":"Краткий итог по кэшу","event_refs":["{cond_id}"]}},{{"text":"оборв"#
    );
    let salvaged = merge_synthesis(
        preset,
        Language::Ru,
        &plan,
        &transcript.utterances,
        &truncated_synth,
    )
    .unwrap();
    assert_eq!(
        salvaged
            .sections
            .iter()
            .find(|s| s.id == "decisions")
            .unwrap()
            .items
            .len(),
        1
    );
    assert_eq!(
        salvaged
            .sections
            .iter()
            .find(|s| s.id == "brief")
            .unwrap()
            .items
            .len(),
        1
    );
    assert_eq!(salvaged.parser_recovered, 1);
    assert!(salvaged
        .sections
        .iter()
        .find(|s| s.id == "questions")
        .unwrap()
        .items[0]
        .text
        .contains("переписать"));

    let scrum = preset::get("scrum").unwrap();
    let scrum_transcript = Transcript {
        utterances: vec![
            utt(0.0, "Анна", "Закончила отладку кэша."),
            utt(1.0, "Борис", "Сборка падает на шаге упаковки."),
        ],
    };
    let scrum_plan = reconcile_map_events(
        vec![
            ev(
                0,
                EventKind::FactOrStatus,
                Some("done"),
                "Завершена отладка кэша",
                Some("Анна"),
                vec![0],
            ),
            ev(
                0,
                EventKind::RiskOrBlocker,
                Some("blockers"),
                "Падение сборки на этапе упаковки",
                Some("Борис"),
                vec![1],
            ),
        ],
        &scrum_transcript,
        scrum,
    );
    let fallback = fallback_parsed_from_events(scrum, Language::Ru, &scrum_plan);
    assert_eq!(
        fallback
            .sections
            .iter()
            .find(|s| s.id == "done")
            .unwrap()
            .items
            .len(),
        1
    );
    assert_eq!(
        fallback
            .sections
            .iter()
            .find(|s| s.id == "blockers")
            .unwrap()
            .items
            .len(),
        1
    );
}

#[test]
fn reconcile_keeps_positive_rules_gates_conditional_tasks_and_splits_speaker_assignee() {
    let preset = preset::get("meeting").unwrap();
    let utterances = vec![
        utt(
            0.0,
            "Анна",
            "Договорились, что релиз в пятницу делать не будем.",
        ),
        utt(
            1.0,
            "Вера",
            "Могу обновить скрипт, только если наладят доступ к стенду.",
        ),
        utt(2.0, "Анна", "Стандартизируем формат логов."),
        utt(3.0, "Борис", "Минуту."),
        utt(4.0, "Вера", "Договорились."),
        utt(5.0, "Борис", "Подготовлю отчёт к понедельнику."),
    ];
    let transcript = Transcript {
        utterances: utterances.clone(),
    };
    let raw_map = r#"{"topics":["Релиз и логи"],"events":[
        {"kind":"agreed","section_id":"decisions","summary":"Не выпускать релиз в пятницу","speaker":"Анна","assignee":"Анна","due":null,"condition":null,"turns":[0]},
        {"kind":"task","section_id":"tasks","summary":"Обновить скрипт при наладке доступа","speaker":"Вера","assignee":"Вера","due":null,"condition":null,"turns":[1]},
        {"kind":"proposal","section_id":"decisions","summary":"Стандартизировать формат логов","speaker":"Анна","assignee":null,"due":null,"condition":null,"turns":[2]},
        {"kind":"task","section_id":"tasks","summary":"Подготовлю отчёт по стенду","speaker":"Вера","assignee":"Борис","due":"к понедельнику","condition":null,"turns":[5]}
    ]}"#;
    let parsed = parse_map_response_salvaged(raw_map, 0, 0, 6, 6).unwrap();
    assert_eq!(parsed.events[0].assignee, None);

    let plan = reconcile_map_events(parsed.events, &transcript, preset);
    let rule = plan.events.iter().find(|e| e.turns == vec![0]).unwrap();
    assert_eq!(rule.kind, EventKind::Agreed);
    assert_eq!(rule.speaker.as_deref(), Some("Анна"));
    assert_eq!(rule.assignee, None);

    let cond_task = plan.events.iter().find(|e| e.turns == vec![1]).unwrap();
    assert_eq!(cond_task.kind, EventKind::Proposal);
    assert_eq!(cond_task.assignee, None);
    assert_ne!(cond_task.section_id, "tasks");

    let delayed_ok = plan.events.iter().find(|e| e.turns == vec![2]).unwrap();
    assert_eq!(delayed_ok.kind, EventKind::Agreed);

    let synth = build_synthesis(preset, &plan, &utterances, Language::Ru, Detail::Normal).unwrap();
    assert!(synth.user.contains("### decisions") && synth.user.contains("### tasks"));
    assert!(synth.user.contains("| автор: Анна"));
    assert!(synth.user.contains("| автор: Вера | исполнитель: Борис"));
    assert!(!synth.user.contains("| исполнитель: Анна"));
}

#[test]
fn strict_legal_prompts_carry_domain_and_tautological_condition_is_skipped() {
    let legal = preset::get("legal").unwrap();
    let utterances = vec![
        utt(
            0.0,
            "Судья Иванова",
            "Проводится предварительное заседание. Представьте справки к следующей дате.",
        ),
        utt(1.0, "Анна", "Прошу приобщить письменные пояснения."),
    ];
    let transcript = Transcript {
        utterances: utterances.clone(),
    };
    let nonce = map_nonce(&transcript);
    let map_p = build_json_map(
        legal,
        &transcript,
        Chunk { start: 0, end: 2 },
        Language::Ru,
        6,
        &nonce,
    );
    assert!(map_p.system.contains("Не путай заявленные требования"));
    assert!(map_p.user.contains("предварительное заседание"));
    assert!(!map_p.user.contains("командные правила"));

    let plan = reconcile_map_events(
        vec![
            ev(
                0,
                EventKind::FactOrStatus,
                Some("substance"),
                "Проведено предварительное заседание",
                Some("Судья Иванова"),
                vec![0],
            ),
            MapEvent {
                assignee: Some("Анна".into()),
                ..ev(
                    0,
                    EventKind::Task,
                    Some("next_steps"),
                    "Представить справки к следующей дате",
                    Some("Судья Иванова"),
                    vec![0],
                )
            },
        ],
        &transcript,
        legal,
    );
    let synth = build_synthesis(legal, &plan, &utterances, Language::Ru, Detail::Normal).unwrap();
    for needle in [
        "Не путай заявленные требования",
        "Строгий протокол",
        "стадию процесса",
        "судья, юрист",
    ] {
        assert!(synth.system.contains(needle), "{needle}");
    }

    // Перефраз самого пункта в condition не дописывается, а реальная оговорка сохраняется.
    let meeting = preset::get("meeting").unwrap();
    let dec_utterances = vec![utt(
        0.0,
        "Анна",
        "Проведём разбор инструментов в среду и перенесём запуск при закрытии замечаний безопасности.",
    )];
    let dec_plan = reconcile_map_events(
        vec![ev(
            0,
            EventKind::Agreed,
            Some("decisions"),
            "Провести разбор инструментов в среду",
            Some("Анна"),
            vec![0],
        )],
        &Transcript {
            utterances: dec_utterances.clone(),
        },
        meeting,
    );
    let raw_synth = r#"{"decisions":[
        {"text":"Провести разбор инструментов для всех сотрудников в среду.","condition":"Разбор инструментов для всех сотрудников в среду","event_refs":["E00"]},
        {"text":"Перенести запуск на среду.","condition":"при закрытии замечаний безопасности","event_refs":["E00"]}
    ],"tasks":[],"sections":[]}"#;
    let parsed =
        merge_synthesis(meeting, Language::Ru, &dec_plan, &dec_utterances, raw_synth).unwrap();
    let decs = parsed
        .sections
        .iter()
        .find(|s| s.id == "decisions")
        .unwrap();
    assert!(!decs.items[0].text.contains("условие:"));
    assert!(decs.items[1]
        .text
        .contains("условие: при закрытии замечаний безопасности"));
}

#[test]
fn resolve_event_refs_blocks_unrelated_far_stitching() {
    let meeting = preset::get("meeting").unwrap();
    let mut utterances: Vec<_> = (0..=85)
        .map(|i| utt(i as f64, "Анна", "Плановая реплика."))
        .collect();
    utterances[10].text = "Обновить макет экрана настроек.".into();
    utterances[80].text = "Подготовить заглушку сервиса отчётов.".into();
    let transcript = Transcript { utterances };
    let plan = reconcile_map_events(
        vec![
            MapEvent {
                assignee: Some("Анна".into()),
                ..ev(
                    0,
                    EventKind::Task,
                    Some("tasks"),
                    "Обновить макет экрана настроек",
                    Some("Анна"),
                    vec![10],
                )
            },
            MapEvent {
                assignee: Some("Анна".into()),
                ..ev(
                    1,
                    EventKind::Task,
                    Some("tasks"),
                    "Подготовить заглушку сервиса отчётов",
                    Some("Анна"),
                    vec![80],
                )
            },
        ],
        &transcript,
        meeting,
    );
    let (e0, e1) = (&plan.events[0].event_id, &plan.events[1].event_id);
    let raw_synth = format!(
        r#"{{"decisions":[],"tasks":[{{"action":"Обновить макет настроек и сделать заглушку отчётов","who":"Анна","due":null,"event_refs":["{e0}","{e1}"]}}],"sections":[{{"section_id":"brief","items":[{{"text":"Обсудили настройки и сервис отчётов.","event_refs":["{e0}","{e1}"]}}]}}]}}"#
    );
    let parsed = merge_synthesis(
        meeting,
        Language::Ru,
        &plan,
        &transcript.utterances,
        &raw_synth,
    )
    .unwrap();
    assert_eq!(
        parsed
            .sections
            .iter()
            .find(|s| s.id == "tasks")
            .unwrap()
            .items[0]
            .evidence,
        vec![10]
    );
    assert_eq!(
        parsed
            .sections
            .iter()
            .find(|s| s.id == "brief")
            .unwrap()
            .items[0]
            .evidence,
        vec![10, 80]
    );
}

#[test]
fn single_pass_grammar_and_synthesis_excerpts_behave_correctly() {
    let meeting = preset::get("meeting").unwrap();
    let sp_short = single_pass_grammar(meeting, Detail::Short, 6_000).unwrap();
    assert!(sp_short.contains("\\\"turns\\\":") && !sp_short.contains("event_refs"));
    let root_short = sp_short
        .lines()
        .find(|l| l.starts_with("root ::="))
        .unwrap();
    assert_eq!(root_short.matches("dec-item").count(), 2);
    assert_eq!(root_short.matches("task-item").count(), 3);

    let sp_norm = single_pass_grammar(meeting, Detail::Normal, 8_000).unwrap();
    let root_norm = sp_norm.lines().find(|l| l.starts_with("root ::=")).unwrap();
    assert_eq!(root_norm.matches("dec-item").count(), 6);
    assert_eq!(root_norm.matches("task-item").count(), 7);

    let utterances = vec![
        utt(
            0.0,
            "Анна",
            "Заморозим формат до среды при готовом тесте стенда.",
        ),
        utt(1.0, "Борис", "Я обновлю схему базы."),
    ];
    let sp_json = r#"{"decisions":[{"text":"Заморозить формат до среды","condition":"при готовом тесте стенда","turns":[0]},{"text":"Фиксируем релиз","condition":"до конца спринта","turns":[0]}],"tasks":[{"action":"Обновить схему базы","who":"Борис","due":null,"turns":[1]}],"sections":[{"section_id":"brief","items":[{"text":"Согласовали формат и схему.","turns":[0,1]}]},{"section_id":"questions","items":[]}]}"#;
    let parsed = parse_single_pass_json(meeting, Language::Ru, &utterances, sp_json).unwrap();
    let decs = parsed
        .sections
        .iter()
        .find(|s| s.id == "decisions")
        .unwrap();
    assert!(decs.items[0]
        .text
        .contains("условие: при готовом тесте стенда"));
    assert!(!decs.items[1].text.contains("условие:"));

    let plan = reconcile_map_events(
        vec![MapEvent {
            condition: Some("при готовом тесте стенда".into()),
            ..ev(
                0,
                EventKind::Agreed,
                Some("decisions"),
                "Заморозить формат",
                Some("Анна"),
                vec![0],
            )
        }],
        &Transcript {
            utterances: utterances.clone(),
        },
        meeting,
    );
    let synth = build_synthesis(meeting, &plan, &utterances, Language::Ru, Detail::Short).unwrap();
    assert!(synth
        .user
        .contains("цитата: «Анна: Заморозим формат до среды"));
}

#[test]
fn reconcile_filters_answered_questions_and_drops_degenerate_tasks() {
    let meeting = preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            utt(0.0, "Анна", "Какой лимит кэша выберем?"),
            utt(1.0, "Борис", "Алиса"),
            utt(2.0, "Анна", "Согласовали лимит кэша 512 мегабайт."),
        ],
    };
    let plan = reconcile_map_events(
        vec![
            ev(
                0,
                EventKind::Question,
                Some("questions"),
                "Какой лимит кэша выберем",
                Some("Анна"),
                vec![0],
            ),
            MapEvent {
                assignee: Some("Алиса".into()),
                due: Some("если успеем закрыть".into()),
                ..ev(
                    0,
                    EventKind::Task,
                    Some("tasks"),
                    "Алиса",
                    Some("Борис"),
                    vec![1],
                )
            },
            ev(
                0,
                EventKind::Agreed,
                Some("decisions"),
                "Согласован лимит кэша 512 мегабайт",
                Some("Анна"),
                vec![2],
            ),
        ],
        &transcript,
        meeting,
    );
    assert!(!plan.events.iter().any(|e| e.kind == EventKind::Question));
    assert!(!plan.events.iter().any(|e| e.kind == EventKind::Task));
    assert!(plan.events.iter().any(|e| e.kind == EventKind::Agreed));
}

#[test]
fn reconcile_and_synthesis_demote_open_uncertainty_and_party_claims() {
    let meeting = preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            utt(0.0, "Анна", "Неясно, кто оплачивал услуги в прошлом году."),
            utt(
                1.0,
                "Борис",
                "Сторона утверждает, что расходы были равными.",
            ),
            utt(
                2.0,
                "Вера",
                "Назначено следующее слушание на 15 мая в 14:00.",
            ),
        ],
    };
    let plan = reconcile_map_events(
        vec![
            ev(
                0,
                EventKind::Agreed,
                Some("decisions"),
                "Неясно, кто оплачивал услуги в прошлом году",
                Some("Анна"),
                vec![0],
            ),
            ev(
                0,
                EventKind::Agreed,
                Some("decisions"),
                "Сторона утверждает, что расходы были равными",
                Some("Борис"),
                vec![1],
            ),
            ev(
                0,
                EventKind::Agreed,
                Some("decisions"),
                "Суд назначил следующее слушание на 15 мая в 14:00",
                Some("Вера"),
                vec![2],
            ),
        ],
        &transcript,
        meeting,
    );
    assert!(plan
        .events
        .iter()
        .any(|e| e.kind == EventKind::Question && e.summary.contains("Неясно")));
    assert!(plan
        .events
        .iter()
        .any(|e| e.kind == EventKind::ExistingStatus && e.summary.contains("утверждает")));
    let agreed: Vec<_> = plan
        .events
        .iter()
        .filter(|e| e.kind == EventKind::Agreed)
        .collect();
    assert_eq!(agreed.len(), 1);
    assert!(agreed[0].summary.contains("15 мая"));

    let sp_json = r#"{"decisions":[{"text":"Истец не представил расчёт по бюджету","condition":null,"turns":[1]},{"text":"Назначено следующее слушание на 15 мая в 14:00","condition":null,"turns":[2]}],"tasks":[],"sections":[]}"#;
    let parsed =
        parse_single_pass_json(meeting, Language::Ru, &transcript.utterances, sp_json).unwrap();
    let decs = parsed
        .sections
        .iter()
        .find(|s| s.id == "decisions")
        .unwrap();
    assert_eq!(decs.items.len(), 1);
    assert!(decs.items[0].text.contains("15 мая"));
}

#[test]
fn dispute_presets_name_subject_roles_and_norms_in_map_prompt() {
    let transcript = Transcript {
        utterances: vec![
            utt(0.0, "Ведущая", "Рассмотрим заявление и требования."),
            utt(1.0, "Анна", "Прошу приобщить пояснения."),
        ],
    };
    let nonce = map_nonce(&transcript);
    let legal = preset::get("legal").unwrap();
    let map_p = build_json_map(
        legal,
        &transcript,
        Chunk { start: 0, end: 2 },
        Language::Ru,
        8,
        &nonce,
    );
    for needle in [
        "предмет разбирательства и заявленные требования",
        "- parties — одним событием состав участников",
        "- norms — ссылки на статьи",
        "Во всех событиях называй участников метками спикеров",
    ] {
        assert!(map_p.user.contains(needle), "{needle}");
    }
    assert!(!map_p
        .system
        .contains("Распределяй события по разделам шаблона"));

    // У остальных строгих пресетов нет разделов спора — их промпт не меняется.
    let therapy_p = build_json_map(
        preset::get("psychology").unwrap(),
        &transcript,
        Chunk { start: 0, end: 2 },
        Language::Ru,
        8,
        &nonce,
    );
    assert!(!therapy_p.user.contains("parties") && !therapy_p.user.contains("norms"));
}
