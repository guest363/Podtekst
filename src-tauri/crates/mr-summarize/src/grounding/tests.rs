use super::*;
use crate::artifact::DeadlineSource;
use crate::parse;
use crate::preset::SectionRole;
use crate::text::Utterance;

fn ground(
    parsed: &ParsedSummary,
    transcript: &Transcript,
    preset: &Preset,
    detail: Detail,
    language: Language,
) -> GroundedSummary {
    let mut scorer = NoReranker;
    super::ground(parsed, transcript, preset, detail, language, &mut scorer)
}

fn u(start: f64, speaker: &str, text: &str) -> Utterance {
    Utterance {
        start,
        end: start + 1.0,
        speaker: speaker.into(),
        text: text.into(),
    }
}

fn run(preset: &str, output: &str, utterances: Vec<Utterance>) -> GroundedSummary {
    let mut scorer = NoReranker;
    run_with_scorer(preset, output, utterances, &mut scorer)
}

fn run_with_scorer(
    preset: &str,
    output: &str,
    utterances: Vec<Utterance>,
    scorer: &mut dyn PairScorer,
) -> GroundedSummary {
    let transcript = Transcript { utterances };
    let preset = crate::preset::get(preset).unwrap();
    let parsed = parse::parse(output, preset).unwrap();
    super::ground(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        scorer,
    )
}

#[test]
fn russian_morphology_supports_task_stems() {
    let summary = run(
        "meeting",
        "## Кратко\n- Обсудили работу.\n## Задачи\n- Обновить документацию.\n- Доделать отчёт.\n",
        vec![
            u(0.0, "Анна", "Обсудили работу."),
            u(1.0, "Борис", "Обновлю документацию."),
            u(2.0, "Борис", "Доделаю отчёт."),
        ],
    );
    let tasks: Vec<_> = summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .map(|s| s.items.iter().map(|i| i.text.as_str()).collect())
        .unwrap_or_default();
    assert_eq!(tasks, vec!["Обновить документацию.", "Доделать отчёт."]);
    assert!(!summary.warnings.contains(&Warning::ItemsDroppedUnsupported));
}

#[test]
fn task_assignee_from_speaker_and_text() {
    let summary = run(
        "meeting",
        "## Кратко\n- Обсудили работу.\n## Задачи\n- Борис доделает отчёт до среды.\n",
        vec![
            u(0.0, "Анна", "Обсудили работу."),
            u(1.0, "Борис", "Борис доделает отчёт до среды."),
        ],
    );
    let task = &summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .unwrap_or_else(|| panic!("{summary:#?}"))
        .items[0]
        .task
        .as_ref()
        .unwrap();
    assert_eq!(task.assignee.as_deref(), Some("Борис"), "{task:?}");
    assert_eq!(task.deadline.as_deref(), Some("до среды"));
}

#[test]
fn task_assignee_from_inverted_name_and_verb() {
    let summary = run(
        "meeting",
        "## Кратко\n- Обсудили работу.\n## Задачи\n- Отчёт подготовит Борис до пятницы.\n",
        vec![
            u(0.0, "Анна", "Обсудили работу."),
            u(1.0, "Борис", "Отчёт подготовит Борис до пятницы."),
        ],
    );
    let task = &summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .unwrap()
        .items[0]
        .task
        .as_ref()
        .unwrap();
    assert_eq!(task.assignee.as_deref(), Some("Борис"));
}

#[test]
fn adjacent_unrelated_deadline_is_not_attached() {
    let summary = run(
        "meeting",
        "## Кратко\n- Обсудили работу.\n## Задачи\n- Подготовить отчёт; Кто: Борис; Срок: на пятницу\n",
        vec![
            u(0.0, "Борис", "Борис подготовит отчёт."),
            u(1.0, "Анна", "Встреча на пятницу перенесена."),
        ],
    );
    let task = &summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .unwrap()
        .items[0]
        .task
        .as_ref()
        .unwrap();
    assert!(task.deadline.is_none(), "чужой срок приклеен: {task:?}");
    assert_eq!(task.assignee.as_deref(), Some("Борис"));
    assert!(summary.warnings.contains(&Warning::DeadlineNotStated));
}

#[test]
fn model_output_is_not_diluted_with_fallback() {
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Анна", "Решили перенести запуск на следующую неделю."),
            u(1.0, "Борис", "Борис доделает отчёт до среды."),
            u(2.0, "Вера", "Вера проверит журнал завтра."),
            u(3.0, "Анна", "Анна обновит документацию к пятнице."),
            u(4.0, "Борис", "Я подготовлю план."),
            u(5.0, "Анна", "Что осталось по бюджету?"),
        ],
    };
    let output = "## Кратко\n- Обсудили запуск.\n## Задачи\n- Подготовить отчёт; Кто: Борис; Срок: до среды\n";
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse(output, preset).unwrap();
    let summary = ground(&parsed, &transcript, preset, Detail::Long, Language::Ru);

    let tasks = summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .expect("tasks потеряны");
    assert_eq!(tasks.items.len(), 1, "{:?}", tasks.items);
    let task = tasks.items[0].task.as_ref().unwrap();
    assert_eq!(task.assignee.as_deref(), Some("Борис"));
    assert_eq!(task.deadline.as_deref(), Some("до среды"));
    assert!(
        summary.sections.iter().all(|s| s.id != "decisions"),
        "fallback подмешал решение: {:?}",
        summary.sections
    );
    assert!(
        summary.sections.iter().all(|s| s.id != "questions"),
        "fallback подмешал вопрос: {:?}",
        summary.sections
    );
    assert!(!summary.warnings.contains(&Warning::FallbackExtracted));
}

#[test]
fn fallback_runs_only_when_model_output_is_empty() {
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Анна", "Решили перенести запуск на следующую неделю."),
            u(1.0, "Борис", "Борис доделает отчёт до среды."),
            u(2.0, "Анна", "Что осталось по бюджету?"),
        ],
    };
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::empty(preset);
    let summary = ground(&parsed, &transcript, preset, Detail::Long, Language::Ru);
    assert!(summary.warnings.contains(&Warning::FallbackExtracted));
    assert!(summary
        .sections
        .iter()
        .any(|s| s.id == "decisions" && !s.items.is_empty()));
    assert!(summary
        .sections
        .iter()
        .any(|s| s.id == "tasks" && !s.items.is_empty()));
    assert!(summary
        .sections
        .iter()
        .any(|s| s.id == "questions" && !s.items.is_empty()));
}

#[test]
fn tasks_and_decisions_survive_brief_flood_at_normal() {
    let mut utterances = Vec::new();
    let mut brief_lines = String::from("## Кратко\n");
    let brief_words = [
        "запуска",
        "бюджета",
        "отчета",
        "документа",
        "журнала",
        "плана",
        "срока",
        "риска",
        "команды",
        "клиента",
        "сервера",
        "макета",
        "релиза",
    ];
    for (i, word) in brief_words.iter().enumerate() {
        let text = format!("Обсудили тему {word} и детали.");
        brief_lines.push_str(&format!("- {text}\n"));
        utterances.push(u(i as f64, "Секретарь", &text));
    }
    let decision = "Решили перенести запуск на следующую неделю.";
    let tasks = [
        "Борис доделает отчёт до среды.",
        "Вера проверит журнал завтра.",
        "Анна обновит документацию к пятнице.",
        "Я подготовлю план.",
    ];
    let question = "Что осталось по бюджету?";
    let mut output = brief_lines;
    output.push_str("## Решения\n");
    output.push_str(&format!("- {decision}\n"));
    output.push_str("## Задачи\n");
    for task in tasks {
        output.push_str(&format!("- {task}\n"));
    }
    output.push_str("## Открытые вопросы\n");
    output.push_str(&format!("- {question}\n"));
    let mut index = 20.0;
    for (speaker, text) in [
        ("Анна", decision),
        ("Борис", tasks[0]),
        ("Вера", tasks[1]),
        ("Анна", tasks[2]),
        ("Борис", tasks[3]),
        ("Анна", question),
    ] {
        utterances.push(u(index, speaker, text));
        index += 1.0;
    }
    let transcript = Transcript { utterances };
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse(&output, preset).unwrap();
    let summary = ground(&parsed, &transcript, preset, Detail::Normal, Language::Ru);

    let tasks_section = summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .expect("tasks");
    assert_eq!(tasks_section.items.len(), 4, "{:?}", tasks_section.items);
    let decisions = summary
        .sections
        .iter()
        .find(|s| s.id == "decisions")
        .expect("decisions");
    assert_eq!(decisions.items.len(), 1);
    let questions = summary
        .sections
        .iter()
        .find(|s| s.id == "questions")
        .expect("questions");
    assert_eq!(questions.items.len(), 1);
    let brief = summary.sections.iter().find(|s| s.id == "brief").unwrap();
    assert!(brief.items.len() <= 4);
    assert_eq!(
        summary
            .sections
            .iter()
            .map(|s| s.items.len())
            .sum::<usize>(),
        10
    );
}

#[test]
fn brief_is_truncated_to_four_without_warning() {
    let mut output = String::from("## Кратко\n");
    let mut utterances = Vec::new();
    let brief_words = [
        "запуска",
        "бюджета",
        "отчета",
        "документа",
        "журнала",
        "плана",
        "срока",
        "риска",
        "команды",
        "клиента",
        "сервера",
        "макета",
        "релиза",
    ];
    for (i, word) in brief_words.iter().enumerate() {
        let text = format!("Обсудили тему {word} и детали.");
        output.push_str(&format!("- {text}\n"));
        utterances.push(u(i as f64, "Секретарь", &text));
    }
    let transcript = Transcript { utterances };
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse(&output, preset).unwrap();
    let summary = ground(&parsed, &transcript, preset, Detail::Normal, Language::Ru);
    let brief = summary.sections.iter().find(|s| s.id == "brief").unwrap();
    assert_eq!(brief.items.len(), 4);
    assert!(!summary.warnings.contains(&Warning::OutputCapped));
}

#[test]
fn model_text_is_not_replaced_by_fallback() {
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Анна", "Коллеги, начинаем."),
            u(1.0, "Борис", "Я считаю, что можно встроить отчёт в план."),
            u(2.0, "Анна", "Решили перенести запуск на следующую неделю."),
            u(3.0, "Борис", "Борис обновит экран до вторника."),
            u(4.0, "Анна", "Что осталось по бюджету?"),
        ],
    };
    let output = "## Кратко\n- Обсудили запуск и сроки.\n";
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse(output, preset).unwrap();
    let summary = ground(&parsed, &transcript, preset, Detail::Normal, Language::Ru);
    assert!(summary.sections.iter().all(|s| s.id != "tasks"));
    assert!(summary.sections.iter().all(|s| s.id != "decisions"));
    assert!(summary.sections.iter().all(|s| s.id != "questions"));
    let brief = summary
        .sections
        .iter()
        .find(|s| s.id == "brief")
        .expect("brief");
    assert_eq!(brief.items.len(), 1, "{:?}", brief.items);
    assert!(!summary.warnings.contains(&Warning::FallbackExtracted));
}

#[test]
fn model_task_is_kept_without_fallback_replacement() {
    let summary = run(
        "meeting",
        "## Кратко\n- Обсудили запуск и сроки.\n## Задачи\n- Вере нужно позвонить клиенту. [#1]",
        vec![
            u(0.0, "Анна", "Обсудили запуск и сроки."),
            u(1.0, "Вера", "Вере нужно позвонить клиенту."),
            u(2.0, "Анна", "Анна позвонит клиенту к пятнице."),
        ],
    );
    let tasks = summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .expect("tasks");
    assert_eq!(tasks.items.len(), 1);
    assert_eq!(tasks.items[0].text, "Вере нужно позвонить клиенту.");
    assert!(!summary.warnings.contains(&Warning::FallbackExtracted));
}

#[test]
fn decision_cue_detection_uses_full_source() {
    let with_cue = Transcript {
        utterances: vec![u(0.0, "Анна", "Решили перенести запуск.")],
    };
    let without = Transcript {
        utterances: vec![u(0.0, "Анна", "Обсудили запуск.")],
    };
    assert!(has_decision_cue(&with_cue));
    assert!(!has_decision_cue(&without));
}

#[test]
fn unsupported_items_are_kept_with_warning() {
    let summary = run(
        "meeting",
        "## Кратко\n- Подготовить отчёт к пятнице.\n- Обсудили запуск.\n",
        vec![u(0.0, "Анна", "Обсудили запуск.")],
    );
    assert_eq!(summary.items_dropped, 0);
    assert!(summary.warnings.contains(&Warning::FactUnverified));
    let items: Vec<_> = summary.sections.iter().flat_map(|s| &s.items).collect();
    assert_eq!(items.len(), 2);
}

#[test]
fn invented_deadline_is_removed() {
    let summary = run(
        "meeting",
        "## Задачи\n- Подготовить отчёт; Кто: Анна; Срок: до пятницы\n",
        vec![u(0.0, "Анна", "Надо подготовить отчёт.")],
    );
    let tasks = summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .unwrap_or_else(|| panic!("{summary:?}"));
    let item = &tasks.items[0];
    assert!(item.task.as_ref().unwrap().deadline.is_none());
    assert!(summary.warnings.contains(&Warning::DeadlineNotStated));
}

#[test]
fn extracted_deadline_is_attached() {
    let summary = run(
        "meeting",
        "## Задачи\n- Подготовить отчёт; Кто: не назначен; Срок: срок не назван\n",
        vec![u(0.0, "Анна", "Надо подготовить отчёт до среды.")],
    );
    let tasks = summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .unwrap_or_else(|| panic!("{summary:?}"));
    let task = tasks.items[0].task.as_ref().unwrap();
    assert_eq!(task.deadline.as_deref(), Some("до среды"));
    assert_eq!(task.deadline_source, DeadlineSource::Extracted);
    assert!(summary.warnings.contains(&Warning::DeadlineRecovered));
}

#[test]
fn unsupported_decision_is_removed() {
    let summary = run(
        "meeting",
        "## Решения\n- Перенести запуск. [#0]\n",
        vec![u(0.0, "Спикер 1", "Предлагаю решение: перенести запуск.")],
    );
    assert!(summary.sections.is_empty());
    assert!(summary.warnings.contains(&Warning::DecisionWithoutCue));
}

#[test]
fn decision_without_cue_is_removed_in_preset_without_brief() {
    let summary = run(
        "personal",
        "## Решения\n- Перейти на новый график.\n",
        vec![u(0.0, "Я", "Обсудил переход на новый график.")],
    );
    assert!(summary.sections.is_empty());
    assert_eq!(summary.items_dropped, 1);
    assert!(summary.warnings.contains(&Warning::DecisionWithoutCue));
}

#[test]
fn negated_utterance_does_not_disable_decisions() {
    let summary = run(
        "meeting",
        "## Решения\n- Решили перенести запуск на среду. [#0]\n",
        vec![
            u(0.0, "Анна", "Решили перенести запуск на среду."),
            u(1.0, "Борис", "Сроки проверки пока не решили."),
        ],
    );
    let decisions = summary
        .sections
        .iter()
        .find(|s| s.id == "decisions")
        .unwrap_or_else(|| panic!("{summary:?}"));
    assert_eq!(decisions.items.len(), 1);
    assert!(!summary.warnings.contains(&Warning::DecisionWithoutCue));
}

#[test]
fn items_dropped_counts_cap_truncation() {
    let summary = run(
        "meeting",
        "## Кратко\n- Первый пункт.\n- Второй пункт.\n- Третий пункт.\n\
         - Четвёртый пункт.\n- Пятый пункт.\n\
         ## Решения\n- Перенести запуск.\n- Согласовать бюджет.\n\
         - Утвердить план.\n- Зафиксировать сроки.\n\
         ## Открытые вопросы\n- Вопрос по бюджету?\n- Вопрос по срокам?\n\
         - Вопрос по составу команды?\n- Вопрос по стенду?\n",
        vec![
            u(0.0, "Анна", "Решили перенести запуск."),
            u(1.0, "Борис", "Бюджет согласовали."),
        ],
    );
    assert!(summary.items_dropped > 0, "{summary:?}");
    let kept: usize = summary.sections.iter().map(|s| s.items.len()).sum();
    assert_eq!(kept + summary.items_dropped, 13);
}

#[test]
fn quote_markers_are_stripped_without_refs() {
    let summary = run(
        "meeting",
        "## Кратко\n- «Точная цитата»\n",
        vec![u(0.0, "Анна", "Точная цитата.")],
    );
    assert_eq!(summary.sections[0].items[0].text, "Точная цитата");
}

#[test]
fn closing_small_talk_is_removed_from_tasks() {
    let summary = run(
        "meeting",
        "## Задачи\n- Всё тогда, всем хорошего дня! Да. Да. Борис, давай я тебе наберу.\n",
        vec![u(
            0.0,
            "Анна",
            "Всё тогда, всем хорошего дня! Да. Да. Борис, давай я тебе наберу.",
        )],
    );
    assert!(
        summary.sections.iter().all(|s| s.id != "tasks"),
        "{:?}",
        summary.sections
    );
    assert_eq!(summary.items_dropped, 1);
    assert!(summary.sections.is_empty());
}

#[test]
fn legal_conclusion_requires_exact_source() {
    let summary = run(
        "legal",
        "## Суть\n- Суд решит дело в пользу истца.\n",
        vec![u(0.0, "Судья", "Суд решит дело в пользу истца.")],
    );
    let item = &summary.sections[0].items[0];
    assert_eq!(item.role, SectionRole::Plain);
    assert!(item.task.is_none());
    assert!(!item.text.contains("не назначен"));
}

#[test]
fn psychology_judgement_is_kept_without_soft_claim_filter() {
    let summary = run(
        "psychology",
        "## Темы сессии\n- У клиента диагноз депрессия.\n",
        vec![u(0.0, "Клиент", "Мне тяжело, я плохо сплю.")],
    );
    assert_eq!(summary.soft_claims_dropped, 0);
    assert!(summary.sections.iter().any(|s| !s.items.is_empty()));
}

#[test]
fn agreement_is_kept_without_soft_claim_filter() {
    let summary = run(
        "scrum",
        "## Сделано\n- Команда согласны с планом запуска.\n",
        vec![u(0.0, "Анна", "Команда обсудила план запуска.")],
    );
    assert_eq!(summary.soft_claims_dropped, 0);
    assert!(summary.sections.iter().any(|s| !s.items.is_empty()));
}

#[test]
fn unsupported_number_is_kept_with_warning() {
    let summary = run(
        "meeting",
        "## Кратко\n- Подготовить отчёт к 14.11.\n",
        vec![u(0.0, "Анна", "Надо подготовить отчёт.")],
    );
    assert_eq!(summary.items_dropped, 0);
    assert!(summary.warnings.contains(&Warning::FactUnverified));
    let brief = summary
        .sections
        .iter()
        .find(|s| s.id == "brief")
        .expect("brief");
    assert_eq!(brief.items[0].text, "Подготовить отчёт к 14.11.");
    assert!(
        summary.sections.iter().all(|s| s.id != "tasks"),
        "fallback не должен подмешивать задачу: {:?}",
        summary.sections
    );
}

#[test]
fn wrong_year_is_kept_with_warning() {
    let summary = run(
        "meeting",
        "## Кратко\n- Подготовить отчёт к 2025.\n",
        vec![u(0.0, "Анна", "Надо подготовить отчёт в 2024 году.")],
    );
    assert_eq!(summary.items_dropped, 0, "{summary:?}");
    assert!(summary.warnings.contains(&Warning::FactUnverified));
}

#[test]
fn speaker_name_supports_hard_fact() {
    let summary = run(
        "meeting",
        "## Кратко\n- Анна подготовит отчёт.\n",
        vec![u(0.0, "Анна", "Подготовит отчёт.")],
    );
    assert_eq!(summary.items_dropped, 0, "{summary:?}");
    assert!(summary
        .sections
        .iter()
        .any(|s| s.id == "brief" && !s.items.is_empty()));
}

#[test]
fn unstated_beneficiary_cannot_be_inferred_from_speaker() {
    let summary = run(
        "meeting",
        "## Задачи\n- Подготовить отчёт для Олега.\n",
        vec![u(0.0, "Олег", "Подготовить отчёт.")],
    );
    assert_eq!(summary.items_dropped, 1, "{summary:?}");
    assert!(summary.sections.is_empty());
}

#[test]
fn sentence_start_infinitive_is_not_a_hard_fact() {
    let summary = run(
        "meeting",
        "## Кратко\n- Пройти проверку документов.\n",
        vec![u(0.0, "Анна", "Проверю документы.")],
    );
    assert_eq!(summary.items_dropped, 0, "{summary:?}");
    assert!(summary
        .sections
        .iter()
        .any(|s| s.id == "brief" && !s.items.is_empty()));
}

#[test]
fn brief_is_not_derived_from_tasks() {
    let summary = run(
        "meeting",
        "## Задачи\n- Подготовить отчёт; Кто: Анна; Срок: срок не назван\n",
        vec![u(0.0, "Анна", "Надо подготовить отчёт.")],
    );
    assert!(summary.sections.iter().all(|s| s.id != "brief"));
    assert!(summary.sections.iter().any(|s| s.id == "tasks"));
    assert!(!summary.warnings.contains(&Warning::BriefDerived));
}

#[test]
fn assignee_from_another_utterance_is_dropped() {
    let summary = run(
        "meeting",
        "## Задачи\n- Подготовить отчёт; Кто: Вера\n",
        vec![
            u(0.0, "Анна", "Надо подготовить отчёт к среде."),
            u(1.0, "Анна", "Обсудили сроки."),
            u(2.0, "Анна", "Проверили план."),
            u(3.0, "Вера", "Вера проверит журнал."),
        ],
    );
    let tasks = summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .expect("task потерян");
    let task = tasks.items[0].task.as_ref().unwrap();
    assert_eq!(task.assignee, None, "чужой спикер назначен исполнителем");
    assert!(summary.warnings.contains(&Warning::AssigneeNotStated));
}

#[test]
fn invented_mid_sentence_name_is_flagged() {
    let summary = run(
        "meeting",
        "## Кратко\n- Подготовит отчёт Анна.\n",
        vec![u(0.0, "Борис", "Подготовит отчёт.")],
    );
    assert_eq!(summary.items_dropped, 0, "{summary:?}");
    assert!(summary.warnings.contains(&Warning::FactUnverified));
    assert!(!summary.sections.is_empty());
}

#[test]
fn sentence_start_verb_is_not_a_hard_fact() {
    let summary = run(
        "meeting",
        "## Кратко\n- Решили перенести запуск.\n",
        vec![u(0.0, "Анна", "Договорились перенести запуск.")],
    );
    assert_eq!(summary.items_dropped, 0, "{summary:?}");
    assert!(summary
        .sections
        .iter()
        .any(|s| s.id == "brief" && !s.items.is_empty()));
}

#[test]
fn sentence_start_common_noun_is_not_a_hard_fact() {
    let summary = run(
        "meeting",
        "## Кратко\n- Команда закрыла проект.\n",
        vec![u(0.0, "Анна", "Мы закрыли проект.")],
    );
    assert_eq!(summary.items_dropped, 0, "{summary:?}");
    assert!(summary
        .sections
        .iter()
        .any(|s| s.id == "brief" && !s.items.is_empty()));
}

#[test]
fn task_survives_reject_words_elsewhere_in_source_utterance() {
    let summary = run(
        "meeting",
        "## Задачи\n- Проверить логи до среды.\n",
        vec![u(
            0.0,
            "Анна",
            "Коллеги, я считаю, что тут есть риск, поэтому я до среды проверю логи.",
        )],
    );
    let tasks = summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .unwrap_or_else(|| panic!("{summary:?}"));
    assert_eq!(tasks.items[0].text, "Проверить логи до среды.");
}

#[test]
fn discussion_is_not_a_task() {
    let summary = run(
        "meeting",
        "## Задачи\n- Обсудить бюджет.\n",
        vec![u(0.0, "Анна", "Задача: обсудить бюджет.")],
    );
    assert!(
        summary.sections.iter().all(|s| s.id != "tasks"),
        "{:?}",
        summary.sections
    );
}

#[test]
fn negated_need_is_not_a_task() {
    for support in ["Не нужно готовить отчёт.", "Не надо готовить отчёт."]
    {
        let summary = run(
            "meeting",
            "## Задачи\n- Подготовить отчёт.\n",
            vec![u(0.0, "Анна", support)],
        );
        assert!(
            summary.sections.iter().all(|s| s.id != "tasks"),
            "{support}: {:?}",
            summary.sections
        );
    }
}

#[test]
fn negated_status_and_agreement_are_kept_without_soft_claim_filter() {
    let status = run(
        "scrum",
        "## В работе\n- Запуск в работе.\n",
        vec![u(0.0, "Анна", "Запуск не в работе.")],
    );
    assert_eq!(status.soft_claims_dropped, 0);
    let agreement = run(
        "scrum",
        "## Сделано\n- Команда согласны с планом.\n",
        vec![u(0.0, "Анна", "Команда не согласны с планом.")],
    );
    assert_eq!(agreement.soft_claims_dropped, 0);
}

#[test]
fn english_sections_and_deadline_are_preserved() {
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Ann", "We decided to move the launch to next week."),
            u(1.0, "Bob", "Bob will update the report by Friday."),
        ],
    };
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse(
        "## Decisions\n- We decided to move the launch to next week.\n## Tasks\n- Update the report; Who: Bob; Due: by Friday\n",
        preset,
    )
    .unwrap();
    let summary = ground(&parsed, &transcript, preset, Detail::Normal, Language::En);
    let decisions = summary
        .sections
        .iter()
        .find(|s| s.id == "decisions")
        .expect("decisions");
    assert_eq!(decisions.title, "Decisions");
    let tasks = summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .expect("tasks");
    assert_eq!(tasks.title, "Tasks");
    let task = tasks.items[0].task.as_ref().unwrap();
    assert_eq!(task.assignee.as_deref(), Some("Bob"));
    assert_eq!(task.deadline.as_deref(), Some("by Friday"));
    assert!(summary.sections.iter().all(|s| s.title != "Задачи"));
}

#[test]
fn deterministic_verification_rejects_proposals_and_unrelated_numbers() {
    let summary = run(
        "meeting",
        "## Решения\n- Перенести запуск. [#0,#1]\n- Купить 80 лицензий. [#2]\n## Задачи\n- Проверить журнал; Кто: Спикер 9; Срок: до среды [#3]",
        vec![
            u(0.0, "Спикер 1", "Предлагаю перенести запуск."),
            u(1.0, "Спикер 2", "Да, согласовано."),
            u(2.0, "Спикер 1", "Предлагаю купить 8 лицензий."),
            u(3.0, "Спикер 2", "Завтра проверю журнал."),
            u(4.0, "Спикер 2", "На складе 80 коробок."),
        ],
    );
    let decisions = &summary.sections[0].items;
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].text, "Перенести запуск.");
    assert_eq!(decisions[0].source_turns, vec![0, 1]);
    let task_item = &summary.sections[1].items[0];
    assert_eq!(task_item.source_turns, vec![3]);
    let task = task_item.task.as_ref().unwrap();
    assert_eq!(task.assignee, None);
    assert_eq!(task.deadline.as_deref(), Some("Завтра"));
}

#[test]
fn cancelled_decision_does_not_survive_grounding() {
    let summary = run(
        "meeting",
        "## Решения\n- Решили перенести запуск. [#0]",
        vec![
            u(0.0, "Спикер 1", "Решили перенести запуск."),
            u(1.0, "Спикер 2", "Начинаем проверку документации."),
            u(2.0, "Спикер 1", "Перенос запуска отменили."),
        ],
    );
    assert!(summary.sections.is_empty());
}

#[test]
fn hallucinated_number_in_decision_is_rejected_without_second_llm() {
    let summary = run(
        "meeting",
        "## Решения\n- Купить 80 лицензий. [#0]",
        vec![u(0.0, "Спикер 1", "Решили купить 8 лицензий.")],
    );
    assert!(summary.sections.is_empty());
    assert!(summary.warnings.contains(&Warning::DecisionWithoutCue));
}

#[test]
fn approval_of_another_topic_does_not_confirm_a_proposal_or_its_duplicate() {
    let summary = run(
        "meeting",
        "## Кратко\n- Запуск переносится на пятницу.\n- Предложили перенос.\n## Решения\n- Запуск переносится на пятницу. [#0,#1]",
        vec![
            u(0.0, "Спикер 1", "Предлагаю перенести запуск на пятницу."),
            u(1.0, "Спикер 2", "Решили купить лицензии."),
        ],
    );
    assert_eq!(summary.sections.len(), 1);
    assert_eq!(summary.sections[0].items.len(), 1);
    assert_eq!(summary.sections[0].items[0].text, "Предложили перенос.");
}

#[test]
fn housekeeping_items_are_dropped_across_all_sections() {
    let summary = run(
        "scrum",
        "\
## Сделано
- Спикер 1 проверил микрофон и динамики, принял участие в обсуждении [#0]
- Борис завершил проверку модуля отчётов [#2]
## Блокеры и риски
- Не работает подключение к звонку, требуется новая ссылка для участия в совещании [#1]
- Уточнение доступа к стенду для Веры не требуется, доступ уже есть [#3]
",
        vec![
            u(0.0, "Спикер 1", "Микрофон и динамики работают."),
            u(1.0, "Спикер 2", "Не получается подключиться по ссылке."),
            u(2.0, "Борис", "Я завершил проверку модуля отчётов."),
            u(3.0, "Вера", "Доступ к стенду уже есть."),
        ],
    );
    assert_eq!(summary.sections.len(), 1);
    assert_eq!(summary.sections[0].id, "done");
    assert_eq!(summary.sections[0].items.len(), 1);
    assert_eq!(
        summary.sections[0].items[0].text,
        "Борис завершил проверку модуля отчётов"
    );
    assert_eq!(summary.sections[0].items[0].source_turns, vec![2]);
    assert!(summary.items_dropped >= 3);
}

struct MockReranker;

impl PairScorer for MockReranker {
    fn score_pairs(&mut self, pairs: &[(&str, &str)]) -> Result<Vec<f32>, String> {
        Ok(pairs
            .iter()
            .map(|(q, d)| {
                if q.contains("незначительный") || q.contains("выдумка") {
                    if d.contains("отчёт") {
                        0.0
                    } else {
                        -6.0
                    }
                } else if q.contains("нагрузочные") && d.contains("нагрузочные")
                {
                    4.5
                } else if q.contains("дизайн") && d.contains("дизайну") {
                    1.0
                } else if q.contains("автотесты") && d.contains("автотесты") {
                    4.0
                } else {
                    -5.0
                }
            })
            .collect())
    }
}

#[test]
fn neural_scorer_ranks_salience_drops_unsupported_and_attaches_source_turns() {
    let mut scorer = MockReranker;
    let summary = run_with_scorer(
        "scrum",
        "\
## В работе
- Анна ведёт правки по дизайну. [#0]
- Полная выдумка без опоры в тексте. [#0]
- Борис не успевает завершить нагрузочные тесты сервиса. [#1]
## Задачи
- Написать автотесты; Кто: Вера; Срок: до пятницы [#2]
",
        vec![
            u(0.0, "Анна", "Я продолжаю правки по дизайну."),
            u(
                1.0,
                "Борис",
                "Задерживаю нагрузочные тесты из-за ошибки сервиса.",
            ),
            u(2.0, "Вера", "Я напишу автотесты до пятницы."),
        ],
        &mut scorer,
    );

    let in_progress = summary
        .sections
        .iter()
        .find(|s| s.id == "in_progress")
        .expect("in_progress");
    assert_eq!(in_progress.items.len(), 2);
    assert!(in_progress.items[0].text.contains("нагрузочные тесты"));
    assert_eq!(in_progress.items[0].source_turns, vec![1]);
    assert!(in_progress.items[1].text.contains("дизайну"));
    assert_eq!(in_progress.items[1].source_turns, vec![0]);

    let tasks = summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .expect("tasks");
    assert_eq!(tasks.items[0].source_turns, vec![2]);
}

#[test]
fn hide_empty_false_and_ignore_chatter_false_preserve_items_without_spurious_warnings() {
    let mut custom = preset::get("meeting").unwrap().clone();
    custom.kind = crate::preset::PresetKind::Custom;
    custom.ignore_chatter = false;
    custom.hide_empty = false;
    custom.sections = vec![
        crate::preset::SectionSpec {
            id: "sec_1".into(),
            title_ru: "Договорённости".into(),
            title_en: "Decisions".into(),
            hint: "".into(),
            role: SectionRole::Decision,
        },
        crate::preset::SectionSpec {
            id: "sec_2".into(),
            title_ru: "Факты".into(),
            title_en: "Facts".into(),
            hint: "".into(),
            role: SectionRole::Plain,
        },
    ]
    .into();
    let utterances = vec![
        u(
            0.0,
            "Анна",
            "Всем привет, давайте созвонимся завтра в 10:00 по новой ссылке.",
        ),
        u(
            1.0,
            "Анна",
            "Подтверждаю, запуск переносим на следующую неделю.",
        ),
    ];
    let parsed = parse::parse(
        "## Договорённости\n- не обсуждалось\n## Факты\n- Созвонимся завтра в 10:00 по новой ссылке [#0].\n",
        &custom,
    )
    .unwrap();
    let grounded = ground(
        &parsed,
        &crate::text::Transcript { utterances },
        &custom,
        Detail::Normal,
        Language::Ru,
    );
    assert_eq!(grounded.sections.len(), 2);
    assert_eq!(grounded.sections[0].items[0].text, "не обсуждалось");
    assert!(!grounded.warnings.contains(&Warning::DecisionWithoutCue));
    assert!(!grounded.warnings.contains(&Warning::FactUnverified));
}

#[test]
fn numbers_support_grouped_clock_and_russian_words() {
    assert!(rules::numbers_supported(
        "Оплатить 150 000 рублей.",
        "Оплатим 150 тысяч рублей."
    ));
    assert!(rules::numbers_supported(
        "Скидка 25% к 14:30.",
        "Скидка двадцать пять процентов к 14 часам 30 минутам."
    ));
    assert!(rules::numbers_supported(
        "Бюджет 150000.",
        "Бюджет сто пятьдесят тысяч."
    ));
    assert!(!rules::numbers_supported(
        "Скидка 50%.",
        "Бюджет сто пятьдесят тысяч."
    ));
    assert!(!rules::numbers_supported(
        "Срок 3 дня.",
        "Выделили треть бюджета."
    ));
    assert!(!rules::numbers_supported("Срок 5 дней.", "На два три дня."));
}

#[test]
fn multi_sentence_turn_with_question_keeps_task_and_cited_meta() {
    let summary = run(
        "meeting",
        "## Задачи\n- Проверить смету [#0]\n- Подготовить отчёт; Кто: Борис; Срок: к пятнице [#1,#2]\n",
        vec![
            u(0.0, "Анна", "Обсудили бюджет? Я проверю смету до среды."),
            u(1.0, "Анна", "Надо подготовить отчёт по релизу."),
            u(2.0, "Борис", "Я подготовлю отчёт к пятнице."),
        ],
    );
    let tasks = summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .expect("tasks");
    assert_eq!(tasks.items.len(), 2, "{:?}", tasks.items);
    let first = tasks.items[0].task.as_ref().unwrap();
    assert_eq!(first.assignee.as_deref(), Some("Анна"));
    assert_eq!(first.deadline.as_deref(), Some("до среды"));
    let second = tasks.items[1].task.as_ref().unwrap();
    assert_eq!(second.assignee.as_deref(), Some("Борис"));
    assert_eq!(second.deadline.as_deref(), Some("к пятнице"));
}

#[test]
fn backchannel_does_not_confirm_decision() {
    for reply in ["Ага", "Угу", "Хорошо", "Ок"] {
        let summary = run(
            "meeting",
            "## Решения\n- Перенести релиз на пятницу. [#0,#1]\n",
            vec![
                u(0.0, "Анна", "Предлагаю перенести релиз на пятницу."),
                u(1.0, "Борис", reply),
            ],
        );
        assert!(
            summary.sections.iter().all(|s| s.id != "decisions"),
            "{reply} не должно подтверждать решение"
        );
    }
}

#[test]
fn render_partial_roundtrips_tasks_and_citations() {
    let preset = crate::preset::get("meeting").unwrap();
    let summary = run(
        "meeting",
        "## Задачи\n- Подготовить отчёт [#0]\n",
        vec![u(0.0, "Борис", "Борис подготовит отчёт до среды.")],
    );
    let rendered = super::render_partial(&summary.sections, Language::Ru);
    assert!(
        rendered.contains("Кто: Борис; Срок: до среды [#0]"),
        "{rendered}"
    );
    let reparsed = parse::parse(&rendered, preset).unwrap();
    let task_item = &reparsed
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .unwrap()
        .items[0];
    assert_eq!(task_item.evidence, vec![0]);
    assert_eq!(
        task_item.task.as_ref().unwrap().assignee.as_deref(),
        Some("Борис")
    );
    assert_eq!(
        task_item.task.as_ref().unwrap().deadline.as_deref(),
        Some("до среды")
    );
}

struct MockVerifier {
    verdicts: Vec<VerifyVerdict>,
    offset: usize,
}

impl MockVerifier {
    fn new(verdicts: Vec<VerifyVerdict>) -> Self {
        Self {
            verdicts,
            offset: 0,
        }
    }
}

impl ClaimVerifier for MockVerifier {
    fn verify_claims(
        &mut self,
        candidates: &[VerifyCandidate],
        _transcript: &Transcript,
        _preset: &Preset,
        _language: Language,
    ) -> Result<Vec<VerifyVerdict>, String> {
        let end = self
            .offset
            .saturating_add(candidates.len())
            .min(self.verdicts.len());
        let slice = self.verdicts.get(self.offset..end).unwrap_or(&[]);
        self.offset += slice.len();
        Ok(slice
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let mut cloned = v.clone();
                cloned.id = i;
                cloned
            })
            .collect())
    }
}

#[test]
fn targeted_verifier_rescues_dialogue_task_and_audits_invented_fields() {
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Анна", "Кирилл, сможешь прогнать нагрузочный тест?"),
            u(1.0, "Кирилл", "Без проблем, к вечеру среды будет готово."),
            u(2.0, "Анна", "Проверь договор от 12.05.2025."),
        ],
    };
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse(
        "## Задачи\n- Прогнать нагрузочный тест; Кто: Кирилл; Срок: к вечеру среды [#0,#1]\n- Проверить договор; Кто: Фантом; Срок: 12.05.2025 [#2]\n",
        preset,
    )
    .unwrap();
    let mut scorer = NoReranker;
    let mut verifier = MockVerifier::new(vec![
        VerifyVerdict {
            id: 0,
            confirmed: true,
            uncertain: false,
            note: None,
            assignee: Some("Кирилл".into()),
            deadline: Some("к вечеру среды".into()),
            turns: vec![0, 1],
        },
        VerifyVerdict {
            id: 1,
            confirmed: true,
            uncertain: false,
            note: None,
            assignee: Some("Фантом".into()),
            deadline: Some("12.05.2025".into()),
            turns: vec![2],
        },
    ]);
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    let tasks = summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .expect("tasks");
    assert_eq!(tasks.items.len(), 2, "{:?}", tasks.items);
    let first = tasks.items[0].task.as_ref().unwrap();
    assert_eq!(first.assignee.as_deref(), Some("Кирилл"));
    assert_eq!(first.deadline.as_deref(), Some("к вечеру среды"));
    assert_eq!(tasks.items[0].source_turns, vec![0, 1]);
    // Пост-аудит отбрасывает выдуманного исполнителя и дату документа «от ...».
    let second = tasks.items[1].task.as_ref().unwrap();
    assert_eq!(second.assignee, None);
    assert_eq!(second.deadline, None);
}

#[test]
fn verifier_rejects_fabricated_questions_misattributed_claims_and_external_cases() {
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Анна", "Нужно чтобы бухгалтерия отвечала за выплаты."),
            u(1.0, "Борис", "На самом деле отвечаю я."),
            u(
                2.0,
                "Вера",
                "На конференции рассказали кейс: у них аналитик должен сделать прототип.",
            ),
        ],
    };
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse(
        "## Кратко\n- Борис предложил бухгалтерии отвечать за выплаты [#0,#1]\n\
         ## Задачи\n- Сделать прототип; Кто: Вера [#2]\n\
         ## Открытые вопросы\n- Нужно ли регулярно обновлять методику? [#2]\n",
        preset,
    )
    .unwrap();
    let mut scorer = NoReranker;
    let mut verifier = MockVerifier::new(vec![
        VerifyVerdict {
            id: 0,
            confirmed: false,
            uncertain: false,
            note: None,
            assignee: None,
            deadline: None,
            turns: vec![],
        },
        VerifyVerdict {
            id: 1,
            confirmed: false,
            uncertain: false,
            note: None,
            assignee: None,
            deadline: None,
            turns: vec![],
        },
        VerifyVerdict {
            id: 2,
            confirmed: false,
            uncertain: false,
            note: None,
            assignee: None,
            deadline: None,
            turns: vec![],
        },
    ]);
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    assert!(summary.sections.is_empty(), "{:?}", summary.sections);
    assert_eq!(summary.items_dropped, 3);
}

#[test]
fn parse_verdicts_json_handles_compact_and_wrapped_arrays() {
    let raw = r#"[{"id":0,"status":"confirmed","assignee":"Борис","deadline":"до среды","turns":[1,2]},{"id":1,"status":"rejected","assignee":null,"deadline":null,"turns":[]}]"#;
    let parsed = parse_verdicts_json(raw).unwrap();
    assert_eq!(parsed.len(), 2);
    assert!(parsed[0].confirmed);
    assert_eq!(parsed[0].assignee.as_deref(), Some("Борис"));
    assert_eq!(parsed[0].turns, vec![1, 2]);
    assert!(!parsed[1].confirmed);

    let unc = parse_verdicts_json(
        r#"[{"id":0,"status":"uncertain","assignee":null,"deadline":null,"turns":[3],"note":"пограничное согласие"}]"#,
    )
    .unwrap();
    assert!(!unc[0].confirmed);
    assert!(unc[0].uncertain);
    assert_eq!(unc[0].note.as_deref(), Some("пограничное согласие"));

    let single = parse_verdicts_json(
        r#"{"status":"confirmed","assignee":null,"deadline":"до среды","turns":[4],"note":null}"#,
    )
    .unwrap();
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].id, 0);
    assert!(single[0].confirmed);
    assert_eq!(single[0].deadline.as_deref(), Some("до среды"));
    assert_eq!(single[0].turns, vec![4]);
}

#[test]
fn internal_markers_and_distant_quarter_deadlines_and_batch_shift_are_handled() {
    assert!(rules::numbers_supported(
        "Сводка по этапам Q1–Q4 и событию E03 выполнена на 100%.",
        "Сводка выполнена на 100 процентов."
    ));
    assert!(rules::numbers_supported_with_speakers(
        "Спикер 2 предложил перенос.",
        "Предлагаю перенести релиз.",
        &["Спикер 2"],
    ));

    // При сбое id в батче пункты перепроверяются по одному, чтобы чужой исполнитель
    // и срок из другого квартала не сдвигались между задачами.
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Борис", "Борис обновит конфиг сборки."),
            u(1.0, "Анна", "Хорошо."),
            u(2.0, "Вера", "Анна подготовит чеклист проверки."),
            u(3.0, "Анна", "Да, беру чеклист."),
            u(4.0, "Анна", "Ок."),
            u(5.0, "Борис", "Аудит бюджета пройдёт до 20 ноября."),
        ],
    };
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse(
        "## Задачи\n\
         - Обновить конфиг сборки; Кто: Борис; Срок: до 20 ноября [#0,#5]\n\
         - Подготовить чеклист проверки; Кто: Анна; Срок: сейчас [#2,#3]\n",
        preset,
    )
    .unwrap();

    struct ShiftedBatchVerifier {
        calls: usize,
    }
    impl ClaimVerifier for ShiftedBatchVerifier {
        fn verify_claims(
            &mut self,
            candidates: &[VerifyCandidate],
            _transcript: &Transcript,
            _preset: &Preset,
            _language: Language,
        ) -> Result<Vec<VerifyVerdict>, String> {
            self.calls += 1;
            if candidates.len() == 2 {
                // Имитируем баг батча: один элемент с чужим исполнителем.
                return Ok(vec![VerifyVerdict {
                    id: 0,
                    confirmed: true,
                    uncertain: false,
                    note: None,
                    assignee: Some("Анна".into()),
                    deadline: Some("до 20 ноября".into()),
                    turns: vec![0, 5],
                }]);
            }
            let c = &candidates[0];
            let (who, due, turns, uncertain, note) = if c.text.contains("конфиг") {
                (
                    Some("#0 | Борис".into()),
                    Some("до 20 ноября".into()),
                    vec![0],
                    false,
                    None,
                )
            } else {
                (
                    Some("Анна".into()),
                    Some("сейчас".into()),
                    vec![2, 3],
                    true,
                    Some("нет точной даты".into()),
                )
            };
            Ok(vec![VerifyVerdict {
                id: 0,
                confirmed: !uncertain,
                uncertain,
                note,
                assignee: who,
                deadline: due,
                turns,
            }])
        }
    }

    let mut scorer = NoReranker;
    let mut verifier = ShiftedBatchVerifier { calls: 0 };
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    assert_eq!(verifier.calls, 2);
    let tasks = summary.sections.iter().find(|s| s.id == "tasks").unwrap();
    assert_eq!(tasks.items.len(), 2);
    let first = &tasks.items[0];
    assert_eq!(
        first.task.as_ref().unwrap().assignee.as_deref(),
        Some("Борис")
    );
    assert_eq!(first.task.as_ref().unwrap().deadline, None);
    assert_eq!(
        first.confidence,
        Some(crate::artifact::ItemConfidence::High)
    );

    let second = &tasks.items[1];
    assert_eq!(
        second.task.as_ref().unwrap().assignee.as_deref(),
        Some("Анна")
    );
    assert_eq!(second.task.as_ref().unwrap().deadline, None);
    assert_eq!(
        second.confidence,
        Some(crate::artifact::ItemConfidence::Low)
    );
    assert_eq!(second.confidence_note.as_deref(), Some("нет точной даты"));
}

#[test]
fn verifier_fallback_deadline_respects_local_window() {
    let mut utterances = vec![u(0.0, "Анна", "Нужно обновить сертификаты доступа.")];
    for idx in 1..=10 {
        utterances.push(u(
            idx as f64,
            "Борис",
            "Разбираем прочий пункт квартальной повестки.",
        ));
    }
    utterances.push(u(11.0, "Анна", "Отчёт по складу сдадим до пятницы."));
    let transcript = Transcript { utterances };
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse(
        "## Задачи\n- Обновить сертификаты доступа; Кто: Анна [#0]\n",
        preset,
    )
    .unwrap();
    let mut scorer = NoReranker;
    let mut verifier = MockVerifier::new(vec![VerifyVerdict {
        id: 0,
        confirmed: true,
        uncertain: false,
        note: None,
        assignee: Some("Анна".into()),
        deadline: None,
        turns: vec![0, 11],
    }]);
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    let tasks = summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .expect("tasks");
    assert_eq!(tasks.items.len(), 1);
    assert_eq!(tasks.items[0].task.as_ref().unwrap().deadline, None);
}

#[test]
fn verify_prompt_explicitly_exempts_questions_from_requiring_decisions() {
    let preset = crate::preset::get("meeting").unwrap();
    let utterances = vec![u(0.0, "Анна", "Уточним нагрузку на шлюз в новом релизе?")];
    let cands = vec![VerifyCandidate {
        id: 0,
        kind: VerifyKind::Question,
        text: "Как поведёт себя шлюз при нагрузке?".into(),
        model_assignee: None,
        model_deadline: None,
        window_turns: vec![0],
    }];

    let ru = crate::prompt::build_verify_with_nonce(
        preset,
        &utterances,
        &cands,
        Language::Ru,
        "0123456789abcdef0123456789abcdef",
    );
    assert!(ru.system.contains("НЕ требуется принятого решения"));
    assert!(!ru.system.contains("assignee"));

    let en = crate::prompt::build_verify_with_nonce(
        preset,
        &utterances,
        &cands,
        Language::En,
        "0123456789abcdef0123456789abcdef",
    );
    assert!(en.system.contains("does NOT require a finalized decision"));
    assert!(!en.system.contains("assignee"));
}

#[test]
fn reranker_ignores_short_backchannels_when_substantive_candidate_exists() {
    struct BackchannelBiasReranker;
    impl PairScorer for BackchannelBiasReranker {
        fn score_pairs(&mut self, pairs: &[(&str, &str)]) -> Result<Vec<f32>, String> {
            Ok(pairs
                .iter()
                .map(|(_, doc)| {
                    if doc.ends_with("Oh.") || doc.ends_with("Ага.") {
                        5.0
                    } else {
                        0.6
                    }
                })
                .collect())
        }
    }

    let summary = run_with_scorer(
        "meeting",
        "## Кратко\n- Перенос очереди сообщений в отдельный контур [#0,#1,#2]\n",
        vec![
            u(
                0.0,
                "Анна",
                "Перенос очереди сообщений в отдельный контур согласован.",
            ),
            u(1.0, "Борис", "Oh."),
            u(2.0, "Борис", "Ага."),
        ],
        &mut BackchannelBiasReranker,
    );
    let brief = summary
        .sections
        .iter()
        .find(|s| s.id == "brief")
        .expect("brief");
    assert_eq!(brief.items.len(), 1);
    assert_eq!(brief.items[0].source_turns, vec![0]);

    // Если кандидатом осталась только короткая реплика подтверждения, не затираем её в ноль.
    let assent_only = run_with_scorer(
        "meeting",
        "## Решения\n- Согласовали перенос очереди сообщений [#0]\n",
        vec![u(0.0, "Борис", "Да.")],
        &mut BackchannelBiasReranker,
    );
    let decisions = assent_only.sections.iter().find(|s| s.id == "decisions");
    if let Some(sec) = decisions {
        if let Some(it) = sec.items.first() {
            assert_eq!(it.source_turns, vec![0]);
        }
    }
}

#[test]
fn dialogue_window_captures_later_decision_rejected_turn() {
    struct CaptureVerifier {
        windows: Vec<Vec<usize>>,
    }
    impl ClaimVerifier for CaptureVerifier {
        fn verify_claims(
            &mut self,
            candidates: &[VerifyCandidate],
            _transcript: &Transcript,
            _preset: &Preset,
            _language: Language,
        ) -> Result<Vec<VerifyVerdict>, String> {
            for c in candidates {
                self.windows.push(c.window_turns.clone());
            }
            Ok(candidates
                .iter()
                .map(|c| VerifyVerdict {
                    id: c.id,
                    confirmed: false,
                    uncertain: false,
                    note: None,
                    assignee: None,
                    deadline: None,
                    turns: Vec::new(),
                })
                .collect())
        }
    }

    let mut utterances = vec![u(0.0, "Анна", "Перенести биллинг на новый шлюз.")];
    for i in 1..=6 {
        utterances.push(u(i as f64, "Вера", "Обсудили текущий статус сборки."));
    }
    utterances.push(u(
        7.0,
        "Борис",
        "Мы не согласовали перенос биллинга на новый шлюз.",
    ));
    let transcript = Transcript { utterances };
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse(
        "## Решения\n- Перенести биллинг на новый шлюз [#0]\n",
        preset,
    )
    .unwrap();
    let mut scorer = NoReranker;
    let mut verifier = CaptureVerifier {
        windows: Vec::new(),
    };
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    assert_eq!(verifier.windows.len(), 1);
    assert!(
        verifier.windows[0].contains(&7),
        "поздний отказ #7 должен попасть в окно верификатора: {:?}",
        verifier.windows[0]
    );
    assert!(summary.sections.iter().all(|s| s.id != "decisions"));
}

#[test]
fn collect_batch_verdicts_retries_on_err_and_marks_decision_task_low_on_miss() {
    struct BatchErrThenSingleVerifier {
        calls: usize,
    }
    impl ClaimVerifier for BatchErrThenSingleVerifier {
        fn verify_claims(
            &mut self,
            candidates: &[VerifyCandidate],
            _transcript: &Transcript,
            _preset: &Preset,
            _language: Language,
        ) -> Result<Vec<VerifyVerdict>, String> {
            self.calls += 1;
            if candidates.len() > 1 {
                return Err("batch json fail".into());
            }
            Ok(vec![VerifyVerdict {
                id: 0,
                confirmed: true,
                uncertain: false,
                note: None,
                assignee: Some("Анна".into()),
                deadline: None,
                turns: candidates[0].window_turns.iter().copied().take(1).collect(),
            }])
        }
    }

    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Анна", "Договорились перенести релиз на среду."),
            u(1.0, "Анна", "Я подготовлю список задач к среде."),
        ],
    };
    let preset = crate::preset::get("meeting").unwrap();
    let known = crate::extract::speaker_names(&transcript.utterances);
    let ctx = evidence::CheckCtx {
        transcript: &transcript,
        preset,
        language: Language::Ru,
        known: &known,
    };
    let batch = vec![
        VerifyCandidate {
            id: 0,
            kind: VerifyKind::Decision,
            text: "Перенести релиз на среду".into(),
            model_assignee: None,
            model_deadline: None,
            window_turns: vec![0],
        },
        VerifyCandidate {
            id: 1,
            kind: VerifyKind::Task,
            text: "Подготовить список задач".into(),
            model_assignee: Some("Анна".into()),
            model_deadline: None,
            window_turns: vec![1],
        },
    ];
    let mut retry_verifier = BatchErrThenSingleVerifier { calls: 0 };
    let recovered = evidence::collect_batch_verdicts(&mut retry_verifier, &batch, &ctx, preset);
    assert_eq!(retry_verifier.calls, 3);
    assert_eq!(recovered.len(), 2);

    struct AlwaysFailVerifier;
    impl ClaimVerifier for AlwaysFailVerifier {
        fn verify_claims(
            &mut self,
            _candidates: &[VerifyCandidate],
            _transcript: &Transcript,
            _preset: &Preset,
            _language: Language,
        ) -> Result<Vec<VerifyVerdict>, String> {
            Err("verifier unavailable".into())
        }
    }
    let parsed = parse::parse(
        "## Решения\n- Решили перенести релиз на среду [#0]\n## Задачи\n- Подготовлю список задач к среде; Кто: Анна [#1]\n",
        preset,
    )
    .unwrap();
    let mut scorer = NoReranker;
    let mut fail_verifier = AlwaysFailVerifier;
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut fail_verifier,
    );
    for sec_id in ["decisions", "tasks"] {
        let sec = summary.sections.iter().find(|s| s.id == sec_id).unwrap();
        assert_eq!(sec.items.len(), 1, "{sec_id}");
        assert_eq!(
            sec.items[0].confidence,
            Some(crate::artifact::ItemConfidence::Low)
        );
        assert_eq!(
            sec.items[0].confidence_note.as_deref(),
            Some("ответ сверки пропущен — проверьте опорные реплики")
        );
    }
}

#[test]
fn verify_grammar_bounds_int_list_and_warns_conditional_readiness() {
    let g = crate::prompt::VERIFY_GRAMMAR;
    assert!(g.starts_with("root ::= \"{\""));
    assert!(!g.contains("\\\"id\\\""));
    assert!(g.contains("int-list ::= \"[\" ws (int (\",\" ws int (\",\" ws int)?)?)? ws \"]\""));
    assert!(g.contains("ws ::= \" \"?"));
    assert!(g.contains("\"\\\"note\\\":\" ws opt-str ws \"}\""));

    let task_g = crate::prompt::verify_grammar(VerifyKind::Task);
    assert!(task_g.contains("rejected ::= \"{\\\"status\\\":\\\"rejected\\\"}\""));
    assert!(task_g.contains("\\\"assignee\\\""));
    assert!(task_g.contains("\\\"deadline\\\""));
    assert!(!task_g.contains("ws ::="));

    let dec_g = crate::prompt::verify_grammar(VerifyKind::Decision);
    assert!(dec_g.contains("rejected ::= \"{\\\"status\\\":\\\"rejected\\\"}\""));
    assert!(!dec_g.contains("\\\"assignee\\\""));
    assert!(!dec_g.contains("\\\"deadline\\\""));

    let preset = crate::preset::get("meeting").unwrap();
    let utterances = vec![u(0.0, "Анна", "Готова помочь, только если починят стенд.")];
    let cands = vec![VerifyCandidate {
        id: 0,
        kind: VerifyKind::Task,
        text: "Помочь со стендом".into(),
        model_assignee: Some("Анна".into()),
        model_deadline: None,
        window_turns: vec![0],
    }];
    let ru = crate::prompt::build_verify_with_nonce(
        preset,
        &utterances,
        &cands,
        Language::Ru,
        "0123456789abcdef0123456789abcdef",
    );
    assert!(ru.system.contains("один JSON-объект"));
    assert!(ru.system.contains("условной готовности"));
    assert!(ru.system.contains("самопоправок о уже действующем статусе"));

    let en = crate::prompt::build_verify_with_nonce(
        preset,
        &utterances,
        &cands,
        Language::En,
        "0123456789abcdef0123456789abcdef",
    );
    assert!(en.system.contains("one JSON object"));
    assert!(en.system.contains("conditional readiness"));
    assert!(en.system.contains("already-existing status"));
}

#[test]
fn llm_verified_full_name_and_negative_rule_survive_while_invented_number_drops() {
    let transcript = Transcript {
        utterances: vec![
            u(
                0.0,
                "Анна Смирнова",
                "Договорились, платформу на финише не меняем и не делаем лишних переключений.",
            ),
            u(
                1.0,
                "Борис Орлов",
                "Я проведу разбор инструментов на следующую среду.",
            ),
            u(2.0, "Борис Орлов", "Выделим 5 тестовых слотов."),
        ],
    };
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse(
        "## Решения\n- Не менять платформу на финише [#0]\n- Выделить 99 слотов [#2]\n\
         ## Задачи\n- Борис Орлов проведёт разбор инструментов; Кто: Борис Орлов; Срок: на следующую среду [#1]\n",
        preset,
    )
    .unwrap();
    let mut scorer = NoReranker;
    let mut verifier = MockVerifier::new(vec![
        VerifyVerdict {
            id: 0,
            confirmed: true,
            uncertain: false,
            note: None,
            assignee: None,
            deadline: None,
            turns: vec![0],
        },
        VerifyVerdict {
            id: 0,
            confirmed: true,
            uncertain: false,
            note: None,
            assignee: Some("Борис Орлов".into()),
            deadline: Some("на следующую среду".into()),
            turns: vec![1],
        },
    ]);
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    let decisions = summary
        .sections
        .iter()
        .find(|s| s.id == "decisions")
        .expect("decisions");
    assert_eq!(decisions.items.len(), 1);
    assert!(decisions.items[0].text.contains("Не менять платформу"));

    let tasks = summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .expect("tasks");
    assert_eq!(tasks.items.len(), 1);
    let meta = tasks.items[0].task.as_ref().unwrap();
    assert_eq!(meta.assignee.as_deref(), Some("Борис Орлов"));
    assert_eq!(meta.deadline.as_deref(), Some("на следующую среду"));
}

#[test]
fn source_turns_capped_to_three_without_duplicates() {
    struct MultiHitReranker;
    impl PairScorer for MultiHitReranker {
        fn score_pairs(&mut self, pairs: &[(&str, &str)]) -> Result<Vec<f32>, String> {
            Ok(vec![4.0; pairs.len()])
        }
    }
    struct ManyTurnsVerifier;
    impl ClaimVerifier for ManyTurnsVerifier {
        fn verify_claims(
            &mut self,
            candidates: &[VerifyCandidate],
            _transcript: &Transcript,
            _preset: &Preset,
            _language: Language,
        ) -> Result<Vec<VerifyVerdict>, String> {
            Ok(candidates
                .iter()
                .map(|c| VerifyVerdict {
                    id: c.id,
                    confirmed: true,
                    uncertain: false,
                    note: None,
                    assignee: c.model_assignee.clone(),
                    deadline: None,
                    turns: vec![4, 1, 1, 2, 0, 3],
                })
                .collect())
        }
    }

    let utterances: Vec<Utterance> = (0..6)
        .map(|i| {
            u(
                i as f64,
                "Анна",
                &format!("Согласовали обновление сервиса мониторинга номер {i}."),
            )
        })
        .collect();
    let transcript = Transcript { utterances };
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse(
        "## Кратко\n- Обновление сервиса мониторинга [#0,#1,#2,#3,#4,#5]\n\
         ## Решения\n- Согласовали обновление сервиса мониторинга [#0,#1,#2,#3,#4,#5]\n",
        preset,
    )
    .unwrap();
    let mut scorer = MultiHitReranker;
    let mut verifier = ManyTurnsVerifier;
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    for sec in &summary.sections {
        for item in &sec.items {
            assert!(
                item.source_turns.len() <= 3,
                "опор больше 3: {:?}",
                item.source_turns
            );
            let mut dedup = item.source_turns.clone();
            dedup.sort_unstable();
            dedup.dedup();
            assert_eq!(item.source_turns, dedup);
        }
    }
}

#[test]
fn full_name_subject_and_llm_verified_plain_avoid_spurious_low_while_catching_ordinals() {
    assert!(!rules::numbers_supported(
        "Нанять третьего инженера.",
        "Нужен ещё один инженер, чтобы было 2 стабильных."
    ));
    assert!(rules::numbers_supported(
        "Нанять второго инженера.",
        "Нужен ещё один инженер, чтобы было 2 стабильных."
    ));
    assert!(rules::numbers_supported(
        "В первую очередь закрыть технический долг.",
        "Закрыть технический долг."
    ));
    assert!(rules::numbers_supported(
        "Объединить два сервиса в один контур.",
        "Объединить сервис А и сервис Б."
    ));

    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Анна Смирнова", "Нам нужен мониторинг очередей."),
            u(
                1.0,
                "Борис Орлов",
                "Предлагаю выделить роль владельца продукта для защиты скоупа.",
            ),
            u(
                2.0,
                "Борис Орлов",
                "Нужен ещё один разработчик, чтобы было 2 стабильных.",
            ),
        ],
    };
    let preset = crate::preset::get("meeting").unwrap();

    // Без LLM-верификатора полное «Имя Фамилия» в начале фразы подтверждается спикером окна.
    let plain_parsed = parse::parse(
        "## Кратко\n- Анна Смирнова отметила нехватку мониторинга очередей [#0]\n",
        preset,
    )
    .unwrap();
    let plain_grounded = ground(
        &plain_parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
    );
    assert!(
        !plain_grounded.warnings.contains(&Warning::FactUnverified),
        "{:?}",
        plain_grounded
    );

    // С LLM-верификатором валидный перефраз с англицизмами сохраняет High,
    // а искажённый порядковый счёт («третьего» вместо 2) получает FactUnverified + Low.
    let verified_parsed = parse::parse(
        "## Открытые вопросы\n\
         - Борис Орлов предлагает роль Product Owner для защиты MVP [#1]\n\
         - Борис Орлов предлагает нанять третьего разработчика [#2]\n",
        preset,
    )
    .unwrap();
    let mut scorer = NoReranker;
    let mut verifier = MockVerifier::new(vec![
        VerifyVerdict {
            id: 0,
            confirmed: true,
            uncertain: false,
            note: None,
            assignee: None,
            deadline: None,
            turns: vec![1],
        },
        VerifyVerdict {
            id: 0,
            confirmed: true,
            uncertain: false,
            note: None,
            assignee: None,
            deadline: None,
            turns: vec![2],
        },
    ]);
    let summary = ground_with_verifier(
        &verified_parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    let qs = summary
        .sections
        .iter()
        .find(|s| s.id == "questions")
        .expect("questions");
    assert_eq!(qs.items.len(), 2);
    assert_eq!(qs.items[0].confidence, Some(ItemConfidence::High));
    assert_eq!(qs.items[1].confidence, Some(ItemConfidence::Low));
    assert!(summary.warnings.contains(&Warning::FactUnverified));
}

#[test]
fn one_word_echo_turn_is_demoted_and_verifier_null_assignee_is_respected() {
    struct MiddleBridgeBiasReranker;
    impl PairScorer for MiddleBridgeBiasReranker {
        fn score_pairs(&mut self, pairs: &[(&str, &str)]) -> Result<Vec<f32>, String> {
            Ok(pairs
                .iter()
                .map(|(_, doc)| {
                    if doc.contains("Позову.") && doc.contains("архитектуру") {
                        5.0
                    } else {
                        1.2
                    }
                })
                .collect())
        }
    }

    let utterances = vec![
        u(
            0.0,
            "Анна Смирнова",
            "Я позову эксперта в следующую среду обсудить переход.",
        ),
        u(1.0, "Борис Орлов", "Позову."),
        u(
            2.0,
            "Анна Смирнова",
            "Он расскажет про их архитектуру и компромиссы.",
        ),
    ];
    let transcript = Transcript {
        utterances: utterances.clone(),
    };
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse(
        "## Задачи\n- Позвать эксперта обсудить архитектуру; Кто: Борис Орлов [#0,#1,#2]\n",
        preset,
    )
    .unwrap();

    let mut scorer = MiddleBridgeBiasReranker;
    let mut verifier = MockVerifier::new(vec![VerifyVerdict {
        id: 0,
        confirmed: true,
        uncertain: false,
        note: None,
        assignee: None,
        deadline: None,
        turns: vec![],
    }]);
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    let tasks = summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .expect("tasks");
    assert_eq!(tasks.items.len(), 1);
    assert!(
        !tasks.items[0].source_turns.contains(&1),
        "однословная вставка #1 не должна вытеснять содержательные реплики: {:?}",
        tasks.items[0].source_turns
    );
    assert_eq!(
        tasks.items[0].task.as_ref().unwrap().assignee,
        None,
        "null от верификатора не должен подменяться черновиком модели"
    );

    let prompt = crate::prompt::build_verify_with_nonce(
        preset,
        &utterances,
        &[VerifyCandidate {
            id: 0,
            kind: VerifyKind::Task,
            text: "Позвать эксперта обсудить архитектуру".into(),
            model_assignee: Some("Борис Орлов".into()),
            model_deadline: None,
            window_turns: vec![0, 1, 2],
        }],
        Language::Ru,
        "0123456789abcdef0123456789abcdef",
    );
    assert!(!prompt.user.contains("MODEL_META"));
}
