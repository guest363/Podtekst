use std::borrow::Cow;

use crate::chunk::Chunk;
use crate::preset::{self, Detail, Preset, PresetKind, ProtocolMode, SectionRole, SectionSpec};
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
fn gbnf_grammars_have_flat_strings_and_support_all_10_presets() {
    for p in &preset::PRESETS {
        let map_g = json_map_grammar(p, 8);
        assert!(
            map_g.contains("string ::= \"\\\"\" char* \"\\\"\""),
            "{}",
            p.id
        );
        assert!(!map_g.contains("char?"), "нельзя bounded char?: {}", p.id);
        assert!(
            !map_g.contains("ws ::="),
            "многопробельные отступы в GBNF: {}",
            p.id
        );
        assert!(
            map_g.contains("nl ::= \"\\n\"?"),
            "нужен перенос между объектами: {}",
            p.id
        );
        assert!(
            map_g.contains("sp ::= \" \"?"),
            "нужен опциональный пробел: {}",
            p.id
        );
        assert!(
            !map_g.contains("\\\"topics\\\":"),
            "неиспользуемое корневое поле topics: {}",
            p.id
        );
        let multi_narr = p
            .sections
            .iter()
            .filter(|s| {
                matches!(s.role, SectionRole::Plain | SectionRole::Status)
                    && !matches!(s.id.as_ref(), "questions" | "open_topics")
            })
            .count()
            > 1;
        if multi_narr {
            for sec in p
                .sections
                .iter()
                .filter(|s| matches!(s.role, SectionRole::Plain | SectionRole::Status))
            {
                assert!(map_g.contains(sec.id.as_ref()), "{}: {}", p.id, sec.id);
            }
        }

        let narr_ids: Vec<&str> = p
            .sections
            .iter()
            .filter(|s| matches!(s.role, SectionRole::Plain | SectionRole::Status))
            .map(|s| s.id.as_ref())
            .collect();
        let synth = synthesis_grammar_for(p, Detail::Normal, 30_000, &narr_ids)
            .expect("unified synthesis обязателен");
        assert!(synth.contains("string ::= \"\\\"\" char* \"\\\"\""));
        assert!(!synth.contains("char?"));
        assert!(!synth.contains("ws ::="));
        assert!(synth.contains("nl ::= \"\\n\"?"));
        assert!(synth.contains("event-ref ::= \"\\\"E\" [0-9] [0-9] \"\\\"\""));
        assert!(synth.contains("ref-list ::= \"[\" event-ref"));
        for sec_id in &narr_ids {
            assert!(synth.contains(sec_id), "{}: {}", p.id, sec_id);
        }
    }
}

#[test]
fn custom_preset_and_prefix_stability_for_prompt_cache_work() {
    let custom = Preset {
        id: Cow::Borrowed("custom-audit"),
        kind: PresetKind::Custom,
        label_ru: Cow::Borrowed("Технический разбор"),
        label_en: Cow::Borrowed("Technical review"),
        short_ru: Cow::Borrowed("Обзор"),
        short_en: Cow::Borrowed("Overview"),
        caution_ru: Cow::Borrowed(""),
        caution_en: Cow::Borrowed(""),
        role: Cow::Borrowed("Инженер"),
        domain: Cow::Borrowed("Технический разбор"),
        protocol_mode: ProtocolMode::Strict,
        ignore_chatter: true,
        hide_empty: true,
        sensitive: false,
        sections: Cow::Owned(vec![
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
        ]),
        speaker_primary: Cow::Borrowed(&[]),
        speaker_secondary: Cow::Borrowed(&[]),
        prompt_version: Cow::Borrowed("custom-v1"),
    };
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
    let prefix0 = p0.user.split(&marker).next().unwrap();
    let prefix1 = p1.user.split(&marker).next().unwrap();
    assert_eq!(prefix0, prefix1, "префикс до DATA должен попадать в KV-кэш");
    assert!(p1.user.contains("[КОНТЕКСТ ДО ФРАГМЕНТА"));
    assert!(p1.user.contains("[#3 | Анна]: Да."));

    // Последовательные короткие реплики одного спикера склеиваются с сохранением индексов.
    let turns_coalesce = vec![
        utt(0.0, "Анна", "Первая фраза"),
        utt(1.2, "Анна", "вторая фраза."),
        utt(2.5, "Борис", "Третья."),
        utt(3.5, "Вера", "Четвёртая."),
        utt(4.5, "Анна", "Пятая."),
        utt(5.5, "Борис", "Шестая."),
    ];
    let tr_coal = Transcript {
        utterances: turns_coalesce,
    };
    let pc = build_json_map(
        &custom,
        &tr_coal,
        Chunk { start: 0, end: 6 },
        Language::Ru,
        6,
        &nonce,
    );
    assert!(
        pc.user
            .contains("[#0 | Анна]: Первая фраза [#1] вторая фраза."),
        "{}",
        pc.user
    );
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
    let map1 = parse_map_response_salvaged(chunk1_json, 1, 1, 6, 6).unwrap();
    mapped.extend(map1.events);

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
    assert!(synth_prompt.user.contains("[E00]"));
    assert!(synth_prompt.user.contains("отменено"));

    let cond_id = plan
        .events
        .iter()
        .find(|e| e.kind == EventKind::ConditionalAgreement)
        .unwrap()
        .event_id
        .clone();
    let task_id = plan
        .events
        .iter()
        .find(|e| e.kind == EventKind::Task)
        .unwrap()
        .event_id
        .clone();
    let prop_id = plan
        .events
        .iter()
        .find(|e| e.kind == EventKind::Proposal)
        .unwrap()
        .event_id
        .clone();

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
    assert!(brief.items[0].text.contains("Q2"));
    assert!(!brief.items[0].text.contains("[E01]"));

    // Обрыв JSON синтеза спасает завершённые решения, задачи и пункты секций.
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
    // Обрыв помечается как восстановление, а срезанная обзорная секция добирается событием.
    assert_eq!(salvaged.parser_recovered, 1);
    let questions = salvaged
        .sections
        .iter()
        .find(|s| s.id == "questions")
        .unwrap();
    assert!(questions.items[0].text.contains("переписать"));
    assert_eq!(parsed.parser_recovered, 0);

    // Запасной прямой перевод событий (при отказе синтеза) сохраняет все роли и разделы пресетов.
    let scrum = preset::get("scrum").unwrap();
    let scrum_transcript = Transcript {
        utterances: vec![
            utt(0.0, "Анна", "Закончила отладку кэша."),
            utt(1.0, "Борис", "Сборка падает на шаге упаковки."),
        ],
    };
    let scrum_events = vec![
        MapEvent {
            chunk_index: 0,
            kind: EventKind::FactOrStatus,
            section_id: Some("done".into()),
            summary: "Завершена отладка кэша".into(),
            speaker: Some("Анна".into()),
            assignee: None,
            due: None,
            condition: None,
            turns: vec![0],
        },
        MapEvent {
            chunk_index: 0,
            kind: EventKind::RiskOrBlocker,
            section_id: Some("blockers".into()),
            summary: "Падение сборки на этапе упаковки".into(),
            speaker: Some("Борис".into()),
            assignee: None,
            due: None,
            condition: None,
            turns: vec![1],
        },
    ];
    let scrum_plan = reconcile_map_events(scrum_events, &scrum_transcript, scrum);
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
    assert!(synth.user.contains("### decisions"));
    assert!(synth.user.contains("### tasks"));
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
            MapEvent {
                chunk_index: 0,
                kind: EventKind::FactOrStatus,
                section_id: Some("substance".into()),
                summary: "Проведено предварительное заседание".into(),
                speaker: Some("Судья Иванова".into()),
                assignee: None,
                due: None,
                condition: None,
                turns: vec![0],
            },
            MapEvent {
                chunk_index: 0,
                kind: EventKind::Task,
                section_id: Some("next_steps".into()),
                summary: "Представить справки к следующей дате".into(),
                speaker: Some("Судья Иванова".into()),
                assignee: Some("Анна".into()),
                due: None,
                condition: None,
                turns: vec![0],
            },
        ],
        &transcript,
        legal,
    );
    let synth = build_synthesis(legal, &plan, &utterances, Language::Ru, Detail::Normal).unwrap();
    assert!(synth.system.contains("Не путай заявленные требования"));
    assert!(synth.system.contains("Строгий протокол"));
    assert!(synth.system.contains("стадию процесса"));
    assert!(synth.system.contains("судья, юрист"));

    // Перефраз самого пункта в condition не дописывается повторно, а реальная оговорка сохраняется.
    let meeting = preset::get("meeting").unwrap();
    let dec_utterances = vec![utt(
        0.0,
        "Анна",
        "Проведём разбор инструментов в среду и перенесём запуск при закрытии замечаний безопасности.",
    )];
    let dec_transcript = Transcript {
        utterances: dec_utterances.clone(),
    };
    let dec_plan = reconcile_map_events(
        vec![MapEvent {
            chunk_index: 0,
            kind: EventKind::Agreed,
            section_id: Some("decisions".into()),
            summary: "Провести разбор инструментов в среду".into(),
            speaker: Some("Анна".into()),
            assignee: None,
            due: None,
            condition: None,
            turns: vec![0],
        }],
        &dec_transcript,
        meeting,
    );
    let raw_synth = r#"{"decisions":[
        {"text":"Провести разбор инструментов для всех сотрудников в среду.","condition":"Разбор инструментов для всех сотрудников в среду","event_refs":["E00"]},
        {"text":"Перенести запуск на среду.","condition":"при закрытии замечаний безопасности","event_refs":["E00"]}
    ],"tasks":[],"sections":[]}"#;
    let parsed = merge_synthesis(meeting, Language::Ru, &dec_plan, &dec_utterances, raw_synth)
        .expect("merge");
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
    let mut utterances = Vec::new();
    for idx in 0..=85 {
        utterances.push(Utterance {
            start: idx as f64,
            end: idx as f64 + 1.0,
            speaker: "Анна".into(),
            text: "Плановая реплика.".into(),
        });
    }
    utterances[10].text = "Обновить макет экрана настроек.".into();
    utterances[80].text = "Подготовить заглушку сервиса отчётов.".into();
    let transcript = Transcript { utterances };
    let plan = reconcile_map_events(
        vec![
            MapEvent {
                chunk_index: 0,
                kind: EventKind::Task,
                section_id: Some("tasks".into()),
                summary: "Обновить макет экрана настроек".into(),
                speaker: Some("Анна".into()),
                assignee: Some("Анна".into()),
                due: None,
                condition: None,
                turns: vec![10],
            },
            MapEvent {
                chunk_index: 1,
                kind: EventKind::Task,
                section_id: Some("tasks".into()),
                summary: "Подготовить заглушку сервиса отчётов".into(),
                speaker: Some("Анна".into()),
                assignee: Some("Анна".into()),
                due: None,
                condition: None,
                turns: vec![80],
            },
        ],
        &transcript,
        meeting,
    );
    let e0 = plan.events[0].event_id.clone();
    let e1 = plan.events[1].event_id.clone();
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
    .expect("merge");
    let tasks = parsed.sections.iter().find(|s| s.id == "tasks").unwrap();
    assert_eq!(tasks.items[0].evidence, vec![10]);
    let brief = parsed.sections.iter().find(|s| s.id == "brief").unwrap();
    assert_eq!(brief.items[0].evidence, vec![10, 80]);
}

#[test]
fn single_pass_grammar_and_synthesis_excerpts_behave_correctly() {
    use crate::preset::Detail;

    let meeting = preset::get("meeting").unwrap();
    let sp_short = single_pass_grammar(meeting, Detail::Short, 6_000).unwrap();
    assert!(sp_short.contains("\\\"turns\\\":"));
    assert!(!sp_short.contains("event_refs"));
    let root_line = sp_short
        .lines()
        .find(|l| l.starts_with("root ::="))
        .unwrap();
    assert_eq!(root_line.matches("dec-item").count(), 2);
    assert_eq!(root_line.matches("task-item").count(), 3);
    let sp_norm_short = single_pass_grammar(meeting, Detail::Normal, 8_000).unwrap();
    let norm_root = sp_norm_short
        .lines()
        .find(|l| l.starts_with("root ::="))
        .unwrap();
    assert_eq!(norm_root.matches("dec-item").count(), 6);
    assert_eq!(norm_root.matches("task-item").count(), 7);

    let utterances = vec![
        Utterance {
            start: 0.0,
            end: 1.0,
            speaker: "Анна".into(),
            text: "Заморозим формат до среды при готовом тесте стенда.".into(),
        },
        Utterance {
            start: 1.0,
            end: 2.0,
            speaker: "Борис".into(),
            text: "Я обновлю схему базы.".into(),
        },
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
            chunk_index: 0,
            kind: EventKind::Agreed,
            section_id: Some("decisions".into()),
            summary: "Заморозить формат".into(),
            speaker: Some("Анна".into()),
            assignee: None,
            due: None,
            condition: Some("при готовом тесте стенда".into()),
            turns: vec![0],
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
            Utterance {
                start: 0.0,
                end: 1.0,
                speaker: "Анна".into(),
                text: "Какой лимит кэша выберем?".into(),
            },
            Utterance {
                start: 1.0,
                end: 2.0,
                speaker: "Борис".into(),
                text: "Алиса".into(),
            },
            Utterance {
                start: 2.0,
                end: 3.0,
                speaker: "Анна".into(),
                text: "Согласовали лимит кэша 512 мегабайт.".into(),
            },
        ],
    };
    let plan = reconcile_map_events(
        vec![
            MapEvent {
                chunk_index: 0,
                kind: EventKind::Question,
                section_id: Some("questions".into()),
                summary: "Какой лимит кэша выберем".into(),
                speaker: Some("Анна".into()),
                assignee: None,
                due: None,
                condition: None,
                turns: vec![0],
            },
            MapEvent {
                chunk_index: 0,
                kind: EventKind::Task,
                section_id: Some("tasks".into()),
                summary: "Алиса".into(),
                speaker: Some("Борис".into()),
                assignee: Some("Алиса".into()),
                due: Some("если успеем закрыть".into()),
                condition: None,
                turns: vec![1],
            },
            MapEvent {
                chunk_index: 0,
                kind: EventKind::Agreed,
                section_id: Some("decisions".into()),
                summary: "Согласован лимит кэша 512 мегабайт".into(),
                speaker: Some("Анна".into()),
                assignee: None,
                due: None,
                condition: None,
                turns: vec![2],
            },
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
            MapEvent {
                chunk_index: 0,
                kind: EventKind::Agreed,
                section_id: Some("decisions".into()),
                summary: "Неясно, кто оплачивал услуги в прошлом году".into(),
                speaker: Some("Анна".into()),
                assignee: None,
                due: None,
                condition: None,
                turns: vec![0],
            },
            MapEvent {
                chunk_index: 0,
                kind: EventKind::Agreed,
                section_id: Some("decisions".into()),
                summary: "Сторона утверждает, что расходы были равными".into(),
                speaker: Some("Борис".into()),
                assignee: None,
                due: None,
                condition: None,
                turns: vec![1],
            },
            MapEvent {
                chunk_index: 0,
                kind: EventKind::Agreed,
                section_id: Some("decisions".into()),
                summary: "Суд назначил следующее слушание на 15 мая в 14:00".into(),
                speaker: Some("Вера".into()),
                assignee: None,
                due: None,
                condition: None,
                turns: vec![2],
            },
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
    let utterances = vec![
        utt(0.0, "Ведущая", "Рассмотрим заявление и требования."),
        utt(1.0, "Анна", "Прошу приобщить пояснения."),
    ];
    let transcript = Transcript {
        utterances: utterances.clone(),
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
    assert!(map_p
        .user
        .contains("предмет разбирательства и заявленные требования"));
    assert!(map_p
        .user
        .contains("- parties — одним событием состав участников"));
    assert!(map_p.user.contains("- norms — ссылки на статьи"));
    assert!(map_p
        .user
        .contains("Во всех событиях называй участников метками спикеров"));
    assert!(!map_p
        .system
        .contains("Распределяй события по разделам шаблона"));
    // У остальных строгих пресетов нет разделов спора — их промпт не меняется.
    let therapy = preset::get("psychology").unwrap();
    let therapy_p = build_json_map(
        therapy,
        &transcript,
        Chunk { start: 0, end: 2 },
        Language::Ru,
        8,
        &nonce,
    );
    assert!(!therapy_p.user.contains("parties"));
    assert!(!therapy_p.user.contains("norms"));
}

#[test]
fn map_grammar_enum_literals_are_terminated_gbnf_strings() {
    // Регресс: потеря закрывающей кавычки в литерале делала грамматику карты
    // невалидной - llama-server отвечал 400 на каждый запрос, итоги падали.
    let legal = preset::get("legal").unwrap();
    let g = crate::structured::grammar::json_map_grammar(legal, 18);
    let expected = "narr-sec ::= \"\\\"substance\\\"\" | \"\\\"parties\\\"\" | \"\\\"facts\\\"\" | \"\\\"norms\\\"\" | \"\\\"questions\\\"\"";
    assert!(g.contains(expected), "{g}");
    // У meeting один раздел решений — правила enum для него не генерируются вовсе.
}
