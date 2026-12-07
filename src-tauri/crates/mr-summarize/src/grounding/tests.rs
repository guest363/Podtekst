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
    assert!(in_progress.items[0].text.contains("дизайну"));
    assert_eq!(in_progress.items[0].source_turns, vec![0]);
    assert!(in_progress.items[1].text.contains("нагрузочные тесты"));
    assert_eq!(in_progress.items[1].source_turns, vec![1]);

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

fn verdict_ok(
    id: usize,
    assignee: Option<&str>,
    deadline: Option<&str>,
    turns: Vec<usize>,
) -> VerifyVerdict {
    VerifyVerdict {
        id,
        quote: None,
        confirmed: true,
        uncertain: false,
        note: None,
        assignee: assignee.map(str::to_owned),
        deadline: deadline.map(str::to_owned),
        turns,
    }
}

fn verdict_rejected(id: usize) -> VerifyVerdict {
    VerifyVerdict {
        id,
        quote: None,
        confirmed: false,
        uncertain: false,
        note: None,
        assignee: None,
        deadline: None,
        turns: Vec::new(),
    }
}

struct FnScorer<F>(F);
impl<F: FnMut(&str, &str) -> f32> PairScorer for FnScorer<F> {
    fn score_pairs(&mut self, pairs: &[(&str, &str)]) -> Result<Vec<f32>, String> {
        Ok(pairs.iter().map(|(q, d)| (self.0)(q, d)).collect())
    }
}

struct FnVerifier<F>(F);
impl<F: FnMut(&[VerifyCandidate]) -> Result<Vec<VerifyVerdict>, String>> ClaimVerifier
    for FnVerifier<F>
{
    fn verify_claims(
        &mut self,
        candidates: &[VerifyCandidate],
        _transcript: &Transcript,
        _preset: &Preset,
        _language: Language,
    ) -> Result<Vec<VerifyVerdict>, String> {
        (self.0)(candidates)
    }
}

fn seq_verifier(verdicts: Vec<VerifyVerdict>) -> impl ClaimVerifier {
    let mut offset = 0usize;
    FnVerifier(move |candidates: &[VerifyCandidate]| {
        let end = offset.saturating_add(candidates.len()).min(verdicts.len());
        let slice = verdicts.get(offset..end).unwrap_or(&[]);
        offset += slice.len();
        Ok(slice
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let mut cloned = v.clone();
                cloned.id = i;
                cloned
            })
            .collect())
    })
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
    let mut verifier = seq_verifier(vec![
        verdict_ok(0, Some("Кирилл"), Some("к вечеру среды"), vec![0, 1]),
        verdict_ok(1, Some("Фантом"), Some("12.05.2025"), vec![2]),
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
    let mut verifier = seq_verifier(vec![
        verdict_rejected(0),
        verdict_rejected(1),
        verdict_rejected(2),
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
fn batch_id_mismatch_triggers_single_item_reverify() {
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

    let mut calls = 0usize;
    let mut scorer = NoReranker;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        calls += 1;
        if candidates.len() == 2 {
            return Ok(vec![verdict_ok(
                0,
                Some("Анна"),
                Some("до 20 ноября"),
                vec![0, 5],
            )]);
        }
        let c = &candidates[0];
        if c.text.contains("конфиг") {
            Ok(vec![verdict_ok(
                0,
                Some("#0 | Борис"),
                Some("до 20 ноября"),
                vec![0],
            )])
        } else {
            Ok(vec![VerifyVerdict {
                id: 0,
                quote: None,
                confirmed: false,
                uncertain: true,
                note: Some("нет точной даты".into()),
                assignee: Some("Анна".into()),
                deadline: Some("сейчас".into()),
                turns: vec![2, 3],
            }])
        }
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    assert_eq!(calls, 3);
    let tasks = summary.sections.iter().find(|s| s.id == "tasks").unwrap();
    assert_eq!(tasks.items.len(), 2);
    assert_eq!(
        tasks.items[0].task.as_ref().unwrap().assignee.as_deref(),
        Some("Борис")
    );
    assert_eq!(tasks.items[0].task.as_ref().unwrap().deadline, None);
    assert_eq!(
        tasks.items[0].confidence,
        Some(crate::artifact::ItemConfidence::High)
    );
    assert_eq!(
        tasks.items[1].task.as_ref().unwrap().assignee.as_deref(),
        Some("Анна")
    );
    assert_eq!(tasks.items[1].task.as_ref().unwrap().deadline, None);
    assert_eq!(
        tasks.items[1].confidence,
        Some(crate::artifact::ItemConfidence::Low)
    );
    assert_eq!(
        tasks.items[1].confidence_note.as_deref(),
        Some("нет точной даты")
    );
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
    let mut verifier = seq_verifier(vec![verdict_ok(0, Some("Анна"), None, vec![0, 11])]);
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
fn reranker_ignores_short_backchannels_when_substantive_candidate_exists() {
    let mut scorer = FnScorer(|_: &str, doc: &str| {
        if doc.ends_with("Oh.") || doc.ends_with("Ага.") {
            5.0
        } else {
            0.6
        }
    });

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
        &mut scorer,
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
        &mut scorer,
    );
    if let Some(sec) = assent_only.sections.iter().find(|s| s.id == "decisions") {
        if let Some(it) = sec.items.first() {
            assert_eq!(it.source_turns, vec![0]);
        }
    }
}

#[test]
fn dialogue_window_captures_later_decision_rejected_turn() {
    let mut windows = Vec::new();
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
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        for c in candidates {
            windows.push(c.window_turns.clone());
        }
        Ok(candidates.iter().map(|c| verdict_rejected(c.id)).collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    assert_eq!(windows.len(), 1);
    assert!(
        windows[0].contains(&7),
        "поздний отказ #7 должен попасть в окно верификатора: {:?}",
        windows[0]
    );
    assert!(summary.sections.iter().all(|s| s.id != "decisions"));
}

#[test]
fn role_cue_matches_word_starts_not_substrings() {
    for text in [
        "Судья: рассмотрим.",
        "Истец просит взыскать.",
        "Ответчик возражает.",
        "Меня зовут Вера, я юрист.",
        "The plaintiff asks to admit.",
    ] {
        assert!(rerank::role_cue(text), "{text}");
    }
    for text in [
        "Давайте обсудим историю задачи.",
        "Нужно ответить на заявку.",
        "Он представляет отчёт.",
        "The historian listed history.",
    ] {
        assert!(!rerank::role_cue(text), "{text}");
    }
}

#[test]
fn item_without_real_support_never_reaches_the_verifier() {
    // Один общий стем («нужно») в каждой реплике - не опора: окно пустое, пункт отбракован без LLM.
    let transcript = Transcript {
        utterances: (0..8)
            .map(|i| {
                u(
                    i as f64,
                    "Анна",
                    &format!("Нужно проверить пункт {i} и записать результат."),
                )
            })
            .collect(),
    };
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse("## Решения\n- Нужно перенести запуск\n", preset).unwrap();
    let mut asked = 0usize;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        asked += candidates.len();
        Ok(candidates
            .iter()
            .map(|c| verdict_ok(c.id, None, None, c.window_turns.clone()))
            .collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut NoReranker,
        &mut verifier,
    );
    assert_eq!(asked, 0);
    assert!(summary.sections.iter().all(|s| s.id != "decisions"));
}

#[test]
fn collect_batch_verdicts_retries_on_err_and_marks_decision_task_low_on_miss() {
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Анна", "Договорились перенести релиз на среду."),
            u(1.0, "Анна", "Я подготовлю список задач к среде."),
        ],
    };
    let preset = crate::preset::get("meeting").unwrap();
    let known = crate::extract::speaker_names(&transcript.utterances);
    let stems: Vec<_> = transcript
        .utterances
        .iter()
        .map(|u| crate::text::stem_set(&u.text))
        .collect();
    let ctx = evidence::CheckCtx {
        transcript: &transcript,
        preset,
        language: Language::Ru,
        known: &known,
        stems: &stems,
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
    let mut calls = 0usize;
    let mut retry_verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        calls += 1;
        if candidates.len() > 1 {
            return Err("batch json fail".into());
        }
        Ok(vec![verdict_ok(
            0,
            Some("Анна"),
            None,
            candidates[0].window_turns.iter().copied().take(1).collect(),
        )])
    });
    let recovered = evidence::collect_batch_verdicts(&mut retry_verifier, &batch, &ctx, preset);
    assert_eq!(calls, 3);
    assert_eq!(recovered.len(), 2);

    let parsed = parse::parse(
        "## Решения\n- Решили перенести релиз на среду [#0]\n## Задачи\n- Подготовлю список задач к среде; Кто: Анна [#1]\n",
        preset,
    )
    .unwrap();
    let mut scorer = NoReranker;
    let mut fail_verifier = FnVerifier(|_: &[VerifyCandidate]| Err("verifier unavailable".into()));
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
fn verify_grammar_bounds_int_list_and_fields() {
    let task_g = crate::prompt::verify_grammar(VerifyKind::Task);
    assert!(task_g.contains("root ::= \"{\\\"quote\\\":\" quote \",\\\"status\\\":\" tail \"}\""));
    // Точные правила фиксируют эскейпы: потеря двойного слэша перед status делает GBNF
    // невалидным, и llama-server отклоняет каждый вызов сверки.
    let task_tail = "tail ::= \"\\\"rejected\\\"\" | \"\\\"confirmed\\\",\\\"assignee\\\":\" opt-str \",\\\"deadline\\\":\" opt-str \",\\\"turns\\\":\" int-list | \"\\\"uncertain\\\",\\\"assignee\\\":\" opt-str \",\\\"deadline\\\":\" opt-str \",\\\"turns\\\":\" int-list \",\\\"note\\\":\" string\n";
    assert!(task_g.contains(task_tail), "{task_g}");
    assert!(task_g.contains("quote ::= \"\\\"\" char+ \"\\\"\""));
    assert!(task_g.contains("\\\"assignee\\\""));
    assert!(task_g.contains("\\\"deadline\\\""));
    assert!(!task_g.contains("ws ::="));

    let dec_g = crate::prompt::verify_grammar(VerifyKind::Decision);
    assert!(dec_g
        .contains("tail ::= \"\\\"rejected\\\"\" | \"\\\"confirmed\\\",\\\"turns\\\":\" int-list"));
    assert!(!dec_g.contains("\\\"assignee\\\""));
    assert!(!dec_g.contains("\\\"deadline\\\""));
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
    let mut verifier = seq_verifier(vec![
        verdict_ok(0, None, None, vec![0]),
        verdict_ok(0, Some("Борис Орлов"), Some("на следующую среду"), vec![1]),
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
    let mut scorer = FnScorer(|_: &str, _: &str| 4.0);
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        Ok(candidates
            .iter()
            .map(|c| {
                verdict_ok(
                    c.id,
                    c.model_assignee.as_deref(),
                    None,
                    vec![4, 1, 1, 2, 0, 3],
                )
            })
            .collect())
    });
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
    // а искажённый порядковый счёт («третьего» вместо 2) отсеивается без Low.
    let verified_parsed = parse::parse(
        "## Открытые вопросы\n\
         - Борис Орлов предлагает роль Product Owner для защиты MVP [#1]\n\
         - Борис Орлов предлагает нанять третьего разработчика [#2]\n",
        preset,
    )
    .unwrap();
    let mut scorer = NoReranker;
    let mut verifier = seq_verifier(vec![verdict_ok(0, None, None, vec![1])]);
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
    assert_eq!(qs.items.len(), 1);
    assert_eq!(qs.items[0].confidence, Some(ItemConfidence::High));
    assert_eq!(summary.items_dropped, 1);
}

#[test]
fn one_word_echo_turn_is_demoted_and_verifier_null_assignee_is_respected() {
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

    let mut scorer = FnScorer(|_: &str, doc: &str| {
        if doc.contains("Позову.") && doc.contains("архитектуру") {
            5.0
        } else {
            1.2
        }
    });
    let mut verifier = seq_verifier(vec![verdict_ok(0, None, None, Vec::new())]);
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

#[test]
fn strict_protocol_verifies_unattributed_plain_claims_with_legal_rules() {
    let legal = crate::preset::get("legal").unwrap();
    let utterances = vec![
        u(
            0.0,
            "Судья Иванова",
            "Заявлено требование о снижении неустойки. Поддерживаете?",
        ),
        u(1.0, "Анна", "Да, поддерживаю."),
    ];
    let transcript = Transcript {
        utterances: utterances.clone(),
    };
    let parsed = parse::parse(
        "## Суть\n- Суд удовлетворил требование о снижении неустойки [#0,#1]\n",
        legal,
    )
    .unwrap();
    let mut verified_texts = Vec::new();
    let mut scorer = NoReranker;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        for c in candidates {
            verified_texts.push(c.text.clone());
        }
        Ok(candidates.iter().map(|c| verdict_rejected(c.id)).collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        legal,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    assert_eq!(verified_texts.len(), 1);
    assert!(summary.sections.is_empty());

    // Строгий режим отличает требования сторон от решений — он для пакетов действий; тезисы
    // «Суть» сверяются по общему правилу судебных ролей.
    let verify_prompt = crate::prompt::build_verify_with_nonce(
        legal,
        &utterances,
        &[VerifyCandidate {
            id: 0,
            kind: VerifyKind::AttributedClaim,
            text: "Суд удовлетворил требование".into(),
            model_assignee: None,
            model_deadline: None,
            window_turns: vec![0, 1],
        }],
        Language::Ru,
        "0123456789abcdef0123456789abcdef",
    );
    assert!(!verify_prompt.system.contains("Строгий юридический режим"));
    assert!(verify_prompt.user.contains("При судебных/спорных ролях"));
}

#[test]
fn brief_stays_chronological_and_lexical_evidence_reaches_verifier_despite_low_bge() {
    struct ReverseBge;
    impl PairScorer for ReverseBge {
        fn score_pairs(&mut self, pairs: &[(&str, &str)]) -> Result<Vec<f32>, String> {
            Ok(pairs
                .iter()
                .map(|(q, d)| {
                    if q.contains("конфиг") && d.contains("конфиг") {
                        -3.0
                    } else if q.contains("нагрузочные") && d.contains("нагрузочные")
                    {
                        4.5
                    } else {
                        -6.0
                    }
                })
                .collect())
        }
    }

    let preset = crate::preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Анна", "Обновили конфиг стенда для сборки."),
            u(1.0, "Борис", "Запустили нагрузочные тесты на сервере."),
        ],
    };
    let parsed = parse::parse(
        "## Кратко\n\
         - Борис запустил нагрузочные тесты на сервере. [#1]\n\
         - Анна обновила конфиг стенда для сборки. [#0]\n",
        preset,
    )
    .unwrap();
    let mut seen_texts = Vec::new();
    let mut scorer = ReverseBge;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        for c in candidates {
            seen_texts.push(c.text.clone());
        }
        Ok(candidates
            .iter()
            .map(|c| {
                let turn = usize::from(!c.text.contains("конфиг"));
                verdict_ok(c.id, None, None, vec![turn])
            })
            .collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    assert!(seen_texts.iter().any(|t| t.contains("конфиг")));
    let brief = summary.sections.iter().find(|s| s.id == "brief").unwrap();
    assert_eq!(brief.items.len(), 2);
    assert!(brief.items[0].text.contains("конфиг"));
    assert!(brief.items[1].text.contains("нагрузочные"));
}

#[test]
fn balanced_meeting_verifies_plain_brief_and_flags_fabricated_numbers() {
    let preset = crate::preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            u(
                0.0,
                "Анна",
                "Релиз перенесли на вторник, а бюджет 5 миллионов.",
            ),
            u(1.0, "Борис", "Тестовый стенд ещё не готов."),
        ],
    };
    let parsed = parse::parse(
        "## Кратко\n\
         - Релиз перенесли на вторник с бюджетом 5 млн. [#0]\n\
         - Тестовый стенд уже полностью готов. [#1]\n\
         - Релиз запланирован на 29 августа. [#0]\n\
         ## Открытые вопросы\n\
         - Успеет ли стенд к 3 сентября? [#1]\n",
        preset,
    )
    .unwrap();
    let mut seen_kinds = Vec::new();
    let mut scorer = NoReranker;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        for c in candidates {
            seen_kinds.push((c.text.clone(), c.kind));
        }
        Ok(candidates
            .iter()
            .map(|c| {
                if c.text.contains("полностью готов") {
                    verdict_rejected(c.id)
                } else {
                    verdict_ok(c.id, None, None, c.window_turns.clone())
                }
            })
            .collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    let brief = summary.sections.iter().find(|s| s.id == "brief").unwrap();
    assert_eq!(brief.items.len(), 2);
    assert!(brief.items[0].text.contains("5 млн"));
    assert_eq!(brief.items[0].confidence, Some(ItemConfidence::High));
    assert!(brief.items[1].text.contains("29 августа"));
    assert_eq!(brief.items[1].confidence, Some(ItemConfidence::Low));
    assert!(seen_kinds
        .iter()
        .any(|(t, k)| t.contains("полностью готов") && *k == VerifyKind::AttributedClaim));
    assert!(
        seen_kinds
            .iter()
            .all(|(t, _)| !t.contains("29 августа") && !t.contains("3 сентября")),
        "числа без опоры не доходят до сверки: {seen_kinds:?}"
    );
    // Вопрос — действие: число без опоры отсекает его, а не помечает.
    assert!(summary
        .sections
        .iter()
        .all(|s| s.items.iter().all(|item| !item.text.contains("3 сентября"))));
    assert_eq!(summary.items_dropped, 2);
}

#[test]
fn assignee_rejects_extra_surname_and_role_noun_in_verifier() {
    let preset = crate::preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Иван", "Я подготовлю схему базы данных."),
            u(1.0, "Анна Смирнова", "Я проверю миграцию схемы."),
        ],
    };
    let parsed = parse::parse(
        "## Задачи\n\
         - Подготовить схему базы данных; Кто: Неизвестный; Срок: срок не назван [#0]\n\
         - Проверить миграцию схемы; Кто: Анна Смирнова; Срок: срок не назван [#1]\n",
        preset,
    )
    .unwrap();
    let mut scorer = NoReranker;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        Ok(candidates
            .iter()
            .map(|c| {
                if c.text.contains("базы") {
                    verdict_ok(c.id, Some("Иван Гаврилов"), None, vec![0])
                } else {
                    verdict_ok(c.id, Some("Анна Смирнова"), None, vec![1])
                }
            })
            .collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    let tasks = summary.sections.iter().find(|s| s.id == "tasks").unwrap();
    assert_eq!(tasks.items[0].task.as_ref().unwrap().assignee, None);
    assert_eq!(
        tasks.items[1].task.as_ref().unwrap().assignee.as_deref(),
        Some("Анна Смирнова")
    );
}

#[test]
fn dialogue_window_keeps_neighbors_on_long_anchor_and_captures_task_cancel() {
    let preset = crate::preset::get("meeting").unwrap();
    let long_anchor = format!(
        "Анна подготовит документацию модуля. {}",
        "деталь ".repeat(350)
    );
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Борис", "Нам нужна актуальная документация модуля."),
            u(1.0, "Анна", &long_anchor),
            u(2.0, "Борис", "Хорошо, сделай в этом формате."),
            u(3.0, "Анна", "Нет, отменяем документацию модуля на потом."),
        ],
    };
    let parsed = parse::parse(
        "## Задачи\n- Подготовить документацию модуля; Кто: Анна; Срок: срок не назван [#1]\n",
        preset,
    )
    .unwrap();
    let mut captured_window = Vec::new();
    let mut scorer = NoReranker;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        captured_window = candidates[0].window_turns.clone();
        Ok(vec![verdict_rejected(0)])
    });
    let _ = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    assert!(captured_window.contains(&0));
    assert!(captured_window.contains(&1));
    assert!(captured_window.contains(&2));
    assert!(captured_window.contains(&3));
}

#[test]
fn dedupe_neural_keeps_distinct_numbers_and_cap_preserves_later_quarters() {
    struct HighSim;
    impl PairScorer for HighSim {
        fn score_pairs(&mut self, pairs: &[(&str, &str)]) -> Result<Vec<f32>, String> {
            Ok(pairs
                .iter()
                .map(|(q, d)| {
                    if let Some(rest) = d.strip_prefix("Анна: ") {
                        let target_part = rest.split(" Анна: ").next().unwrap_or(rest);
                        let q_num = q
                            .split_whitespace()
                            .find(|w| w.chars().all(|c| c.is_ascii_digit()));
                        if q_num.is_some_and(|n| {
                            target_part
                                .split_whitespace()
                                .any(|w| w.trim_end_matches('.') == n)
                        }) {
                            if q_num == Some("25") {
                                4.5
                            } else {
                                4.0
                            }
                        } else {
                            -5.0
                        }
                    } else {
                        3.0
                    }
                })
                .collect())
        }
    }

    let preset = crate::preset::get("meeting").unwrap();
    let mut utterances: Vec<Utterance> = (0..20)
        .map(|idx| {
            u(
                idx as f64,
                "Анна",
                &format!("Обновили модуль {idx} на стенде сборки."),
            )
        })
        .collect();
    utterances[0].text = "Обновили модуль 0 и проверили 25 тестов на стенде.".into();
    let mut md = String::from(
        "## Кратко\n\
         - Проверили 25 тестов стенда. [#0]\n",
    );
    let turns = [0usize, 5, 6, 10, 11, 16, 18];
    for idx in turns {
        md.push_str(&format!(
            "- Модуль {idx} обновлён на стенде сборки. [#{idx}]\n"
        ));
    }
    let parsed = parse::parse(&md, preset).unwrap();
    let transcript = Transcript { utterances };
    let mut scorer = HighSim;
    let summary = super::ground(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
    );
    let brief = summary.sections.iter().find(|s| s.id == "brief").unwrap();
    assert_eq!(brief.items.len(), 4);
    assert!(brief.items.iter().any(|i| i.text.contains("25 тестов")));
    assert!(brief
        .items
        .iter()
        .any(|i| i.source_turns.iter().any(|&t| t >= 15)));
}

#[test]
fn risk_gating_skips_safe_plain_while_auditing_polarity_and_stripping_invented_condition() {
    let preset = crate::preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Спикер 1", "Обсудили текущую архитектуру сервиса."),
            u(1.0, "Спикер 2", "Тестовый стенд ещё не готов к нагрузке."),
            u(2.0, "Анна", "Согласовали перенос релиза на вторник."),
        ],
    };
    let parsed = parse::parse(
        "## Кратко\n\
         - Обсудили текущую архитектуру сервиса [#0]\n\
         - Тестовый стенд полностью готов к нагрузке [#1]\n\
         ## Решения\n\
         - Перенести релиз на вторник (условие: до конца спринта) [#2]\n",
        preset,
    )
    .unwrap();
    let mut verified_texts = Vec::new();
    let mut scorer = NoReranker;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        for c in candidates {
            verified_texts.push(c.text.clone());
        }
        Ok(candidates
            .iter()
            .map(|c| {
                if c.kind == VerifyKind::AttributedClaim && c.text.contains("полностью готов")
                {
                    verdict_rejected(c.id)
                } else if c.kind == VerifyKind::AttributedClaim {
                    verdict_ok(c.id, None, None, c.window_turns.clone())
                } else {
                    verdict_ok(c.id, None, None, vec![2])
                }
            })
            .collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    assert!(!verified_texts.iter().any(|t| t.contains("архитектуру")));
    assert!(verified_texts.iter().any(|t| t.contains("полностью готов")));
    let brief = summary.sections.iter().find(|s| s.id == "brief").unwrap();
    assert_eq!(brief.items.len(), 1);
    assert!(brief.items[0].text.contains("архитектуру"));
    let decs = summary
        .sections
        .iter()
        .find(|s| s.id == "decisions")
        .unwrap();
    assert_eq!(decs.items[0].text, "Перенести релиз на вторник");
}

#[test]
fn cited_overlap_caps_bge_candidates_to_two() {
    let mut bge_calls = 0usize;
    let mut scorer = FnScorer(|_: &str, _: &str| {
        bge_calls += 1;
        3.0
    });
    let utterances: Vec<Utterance> = (0..10)
        .map(|i| u(i as f64, "Анна", &format!("Обсудили план релиза этап {i}.")))
        .collect();
    let _ = run_with_scorer(
        "meeting",
        "## Кратко\n- Обсудили план релиза этап 5 [#5]\n",
        utterances,
        &mut scorer,
    );
    assert!(bge_calls <= 2, "bge_calls={bge_calls}");
}

#[test]
fn conditional_deadline_is_rejected_while_verifier_null_recovers_named_subject() {
    let preset = crate::preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Анна", "Что там со сборкой?"),
            u(1.0, "Я", "Макс исправит конфиг если успеет закрыть ветку."),
        ],
    };
    let sp_json = r#"{"decisions":[],"tasks":[{"action":"Макс исправит конфиг сборки","who":"Макс","due":"если успеет закрыть","turns":[1]}],"sections":[]}"#;
    let parsed = crate::structured::parse_single_pass_json(
        preset,
        Language::Ru,
        &transcript.utterances,
        sp_json,
    )
    .unwrap();
    let mut scorer = NoReranker;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        Ok(candidates
            .iter()
            .map(|c| VerifyVerdict {
                id: c.id,
                quote: None,
                confirmed: true,
                uncertain: false,
                note: None,
                assignee: None,
                deadline: Some("если успеет закрыть".into()),
                turns: vec![1],
            })
            .collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    let tasks = summary.sections.iter().find(|s| s.id == "tasks").unwrap();
    let meta = tasks.items[0].task.as_ref().unwrap();
    assert_eq!(meta.assignee.as_deref(), Some("Макс"));
    assert_eq!(meta.deadline, None);
}

#[test]
fn brief_survives_rejected_decision_and_cross_section_dedups_cleanly() {
    let preset = crate::preset::get("meeting").unwrap();
    let utterances = vec![
        u(0.0, "Анна", "Оценили перенос базы в два дня."),
        u(1.0, "Борис", "Да, договорились и запускаем."),
        u(
            2.0,
            "Виктор",
            "Надо провести вводный разбор по инструментам.",
        ),
        u(3.0, "Мария", "Я сделаю вводный разбор для команды."),
        u(
            4.0,
            "Анна",
            "Проводить еженедельную синхронизацию команды в офисе.",
        ),
        u(
            5.0,
            "Борис",
            "Договорились, правило еженедельной синхронизации фиксируем.",
        ),
    ];
    let transcript = Transcript { utterances };
    let parsed = parse::parse(
        "## Кратко\n\
         - Оценили перенос базы в два дня. [#0]\n\
         - Стороны обсудили подготовку отчёта. [#1]\n\
         ## Решения\n\
         - Оценили перенос базы в два дня. [#0]\n\
         - Провести вводный разбор по инструментам. [#2,#3]\n\
         - Проводить еженедельную синхронизацию команды в офисе. [#4,#5]\n\
         ## Задачи\n\
         - Провести вводный разбор по инструментам; Кто: Мария [#2,#3]\n\
         - Проводить еженедельную синхронизацию команды в офисе [#4,#5]\n\
         ## Открытые вопросы\n\
         - Стороны обсудили подготовку отчёта. [#1]\n",
        preset,
    )
    .unwrap();
    let mut scorer = NoReranker;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        Ok(candidates
            .iter()
            .map(|c| {
                if c.kind == VerifyKind::Decision && c.text.contains("перенос базы") {
                    verdict_rejected(c.id)
                } else {
                    verdict_ok(c.id, None, None, c.window_turns.clone())
                }
            })
            .collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    let brief = summary.sections.iter().find(|s| s.id == "brief").unwrap();
    assert!(brief.items.iter().any(|i| i.text.contains("перенос базы")));
    let decisions = summary
        .sections
        .iter()
        .find(|s| s.id == "decisions")
        .unwrap();
    assert!(decisions
        .items
        .iter()
        .any(|i| i.text.contains("синхронизацию")));
    assert!(!decisions
        .items
        .iter()
        .any(|i| i.text.contains("вводный разбор")));
    let tasks = summary.sections.iter().find(|s| s.id == "tasks").unwrap();
    assert_eq!(tasks.items.len(), 1);
    assert!(tasks.items[0].text.contains("вводный разбор"));
    assert!(summary.sections.iter().all(|s| s.id != "questions"));
}

#[test]
fn verbatim_repeat_across_narrative_sections_keeps_the_first_copy() {
    let preset = crate::preset::get("legal").unwrap();
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Судья", "Рассмотрим расчёт неустойки."),
            u(1.0, "Истец", "Расчёт неустойки представляется завышенным."),
            u(2.0, "Ответчик", "Товар был с браком."),
        ],
    };
    let parsed = parse::parse(
        "## Суть\n\
         - Товар был с браком. [#2]\n\
         ## Стороны и роли\n\
         - Истец считает расчёт неустойки завышенным. [#1]\n\
         ## Факты и доводы\n\
         - Истец считает расчёт неустойки завышенным. [#1]\n\
         - Ответчик указал на брак товара. [#2]\n",
        preset,
    )
    .unwrap();
    let summary = ground(&parsed, &transcript, preset, Detail::Normal, Language::Ru);
    let count = |text: &str| {
        summary
            .sections
            .iter()
            .map(|s| s.items.iter().filter(|i| i.text.contains(text)).count())
            .sum::<usize>()
    };
    assert_eq!(count("завышенным"), 1, "{:?}", summary.sections);
    // Перефраз другой мысли в соседнем разделе остаётся.
    assert_eq!(count("брак"), 2);
    let parties = summary.sections.iter().find(|s| s.id == "parties").unwrap();
    assert_eq!(parties.items.len(), 1);
}

#[test]
fn task_assignee_guards_ya_delegation_recovers_vocative_party_and_far_deadline() {
    let preset = crate::preset::get("meeting").unwrap();
    let mut utterances = vec![
        u(0.0, "Я", "Так, Алиса, подготовь схему отчёта."),
        u(1.0, "Я", "Ты как сделаешь заглушку сразу напиши."),
        u(
            2.0,
            "Собеседник 1",
            "Истец на прошлом заседании подал жалобу.",
        ),
        u(
            3.0,
            "Собеседник 2",
            "Вам необходимо представить справки по доходам.",
        ),
        u(4.0, "Собеседник 1", "Хорошо, проведём обучающий разбор."),
    ];
    for idx in 5..=14 {
        utterances.push(u(idx as f64, "Собеседник 2", "Продолжаем общую повестку."));
    }
    utterances.push(u(
        15.0,
        "Собеседник 1",
        "Давайте назначим на следующую среду.",
    ));
    let transcript = Transcript { utterances };
    let parsed = parse::parse(
        "## Задачи\n\
         - Подготовить схему отчёта [#0]\n\
         - Сделать заглушку экрана [#1]\n\
         - Истец представить справки по доходам [#3]\n\
         - Провести обучающий разбор; Кто: Борис [#4,#15]\n",
        preset,
    )
    .unwrap();
    let mut scorer = NoReranker;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        Ok(candidates
            .iter()
            .map(|c| {
                let assignee = c.text.contains("заглушку").then_some("Я");
                let turns = if c.text.contains("обучающий разбор") {
                    vec![4, 15]
                } else if c.text.contains("заглушку") {
                    vec![1]
                } else if c.text.contains("схему") {
                    vec![0]
                } else if c.text.contains("справки") {
                    vec![3]
                } else {
                    c.window_turns.clone()
                };
                verdict_ok(c.id, assignee, None, turns)
            })
            .collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    let tasks = summary.sections.iter().find(|s| s.id == "tasks").unwrap();
    assert_eq!(
        tasks.items[0].task.as_ref().unwrap().assignee.as_deref(),
        Some("Алиса")
    );
    assert_eq!(tasks.items[1].task.as_ref().unwrap().assignee, None);
    assert_eq!(
        tasks.items[2].task.as_ref().unwrap().assignee.as_deref(),
        Some("Истец")
    );
    assert_eq!(
        tasks.items[3].task.as_ref().unwrap().deadline.as_deref(),
        Some("на следующую среду")
    );
}

#[test]
fn cross_section_condition_risk_plain_intro_and_decision_merge() {
    let preset = crate::preset::get("meeting").unwrap();
    let mut utterances = vec![
        u(
            0.0,
            "Анна",
            "Перенесли публикацию модуля при закрытии замечаний.",
        ),
        u(
            1.0,
            "Собеседник 1",
            "Как представитель ответчика подтверждаю подачу акта.",
        ),
    ];
    for idx in 2..=12 {
        utterances.push(u(idx as f64, "Анна", "Прочие пункты рабочей повестки."));
    }
    utterances.push(u(
        13.0,
        "Собеседник 1",
        "Обновили шлюз и интерфейс модуля в текущем цикле.",
    ));
    utterances.push(u(
        14.0,
        "Анна",
        "Внедрили правило проверки схемы для всей команды.",
    ));
    utterances.push(u(
        15.0,
        "Анна",
        "Следующая сессия 15 мая в 14:00, сессия проходит в закрытом формате.",
    ));
    let transcript = Transcript { utterances };
    let parsed = parse::parse(
        "## Кратко\n\
         - Обновили шлюз API и модуль в текущем цикле [#13]\n\
         ## Решения\n\
         - Перенести публикацию модуля (условие: при закрытии замечаний) [#0]\n\
         - Внедрить правило проверки схемы для всей команды [#14]\n\
         - Назначить следующую сессию на 15 мая в 14:00 [#15]\n\
         - Следующая сессия проходит в закрытом формате [#15]\n\
         ## Задачи\n\
         - Внедрить правило проверки схемы для всей команды; Кто: Анна [#14]\n\
         ## Открытые вопросы\n\
         - Перенести публикацию модуля на следующей неделе [#0]\n",
        preset,
    )
    .unwrap();
    let mut verified_brief = false;
    let mut brief_has_intro = false;
    let mut scorer = NoReranker;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        for c in candidates {
            if c.kind == VerifyKind::AttributedClaim {
                verified_brief = true;
                brief_has_intro = c.window_turns.contains(&1);
            }
        }
        Ok(candidates
            .iter()
            .map(|c| {
                let turns = if c.text.contains("сесси") {
                    vec![15]
                } else {
                    c.window_turns.clone()
                };
                verdict_ok(c.id, None, None, turns)
            })
            .collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    assert!(
        verified_brief,
        "Кратко с новой аббревиатурой должно проверяться"
    );
    assert!(
        brief_has_intro,
        "окно Кратко должно захватить раннюю роль для Собеседника 1"
    );
    assert!(summary.sections.iter().any(|s| s.id == "brief"));
    let decs = summary
        .sections
        .iter()
        .find(|s| s.id == "decisions")
        .unwrap();
    assert!(decs.items.iter().any(|i| i.text.contains("правило")));
    let session = decs
        .items
        .iter()
        .filter(|i| i.text.contains("сесси"))
        .collect::<Vec<_>>();
    assert_eq!(
        session.len(),
        1,
        "дубль по одному якорю должен склеиться: {session:?}"
    );
    assert!(session[0].text.contains("15 мая") && session[0].text.contains("закрытом"));
    assert!(summary.sections.iter().all(|s| s.id != "questions"));
}

#[test]
fn far_turn_pruning_post_anchor_priority_and_effort_estimate_guard() {
    let preset = crate::preset::get("meeting").unwrap();
    let mut utterances = Vec::new();
    for idx in 0..=60 {
        utterances.push(u(idx as f64, "Анна", "Рабочая тема спринта."));
    }
    utterances[5] = u(5.0, "Анна", "Исправить ошибки интерфейса в ветке.");
    utterances[6] = u(6.0, "Борис", "Да, исправляем интерфейс.");
    utterances[7] = u(7.0, "Вера", "Проверяем интерфейсный поток.");
    utterances[8] = u(8.0, "Анна", "Подтверждено в интерфейсе.");
    utterances[10] = u(
        10.0,
        "Виктор",
        "Однако всё на Алису не переносим, вместо этого правим сами.",
    );
    utterances[55] = u(55.0, "Виктор", "Подготовить десять новых задач по базе.");

    let transcript = Transcript { utterances };
    let parsed = parse::parse(
        "## Задачи\n\
         - Исправить ошибки интерфейса в ветке [#5,#6,#7,#55]\n\
         - Оценка модуля импорта\n",
        preset,
    )
    .unwrap();
    let mut window = Vec::new();
    let mut scorer = NoReranker;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        if let Some(c) = candidates.iter().find(|c| c.text.contains("интерфейса")) {
            window = c.window_turns.clone();
        }
        Ok(candidates
            .iter()
            .map(|c| {
                let turns = if c.text.contains("сесси") {
                    vec![15]
                } else {
                    c.window_turns.clone()
                };
                verdict_ok(c.id, None, None, turns)
            })
            .collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    let tasks = summary.sections.iter().find(|s| s.id == "tasks").unwrap();
    assert!(
        !tasks.items[0].source_turns.contains(&55),
        "далёкий #55 без пересечения тем не должен склеиваться: {:?}",
        tasks.items[0].source_turns
    );
    assert!(
        window.contains(&10),
        "окно должно приоритетно включать реплику корректировки #10: {window:?}"
    );
    assert!(crate::extract::is_degenerate_task_text(
        "Оценка модуля импорта",
        None,
        &[]
    ));
}

#[test]
fn deadline_topic_vocative_neighbor_and_forward_cancellation() {
    let preset = crate::preset::get("meeting").unwrap();
    let utterances = vec![
        u(0.0, "Я", "Проверить отчёт по разбору нужно сегодня."),
        u(1.0, "Я", "Реализовать фильтр исключений в модуле анализа."),
        u(2.0, "Я", "Так, Алиса."),
        u(3.0, "Собеседник 1", "Доделать макеты для панели экспорта."),
        u(4.0, "Борис", "Сделать тесты и написать документацию к ним."),
        u(5.0, "Анна", "Хорошо, посмотрим позже."),
        u(6.0, "Борис", "Документацию даже брать не будем, отпадает."),
    ];
    let transcript = Transcript { utterances };
    let parsed = parse::parse(
        "## Задачи\n\
         - Реализовать фильтр исключений в модуле анализа [#0,#1]\n\
         - Доделать макеты для панели экспорта [#3]\n\
         - Написать документацию для тестов [#4]\n",
        preset,
    )
    .unwrap();
    let mut seen_windows: Vec<(String, Vec<usize>)> = Vec::new();
    let mut scorer = NoReranker;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        for c in candidates {
            seen_windows.push((c.text.clone(), c.window_turns.clone()));
        }
        Ok(candidates
            .iter()
            .map(|c| {
                let turns = if c.text.contains("фильтр") {
                    vec![0, 1]
                } else {
                    c.window_turns.clone()
                };
                verdict_ok(c.id, None, None, turns)
            })
            .collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    let tasks = summary.sections.iter().find(|s| s.id == "tasks").unwrap();
    assert_eq!(tasks.items[0].task.as_ref().unwrap().deadline, None);
    assert_eq!(
        tasks.items[1].task.as_ref().unwrap().assignee.as_deref(),
        Some("Алиса")
    );
    let doc_window = seen_windows
        .iter()
        .find(|(t, _)| t.contains("документацию"))
        .map(|(_, w)| w)
        .unwrap();
    assert!(doc_window.contains(&6), "window={doc_window:?}");
}

#[test]
fn numeric_cluster_priority_protected_decision_dedupe_and_backward_override() {
    let preset = crate::preset::get("meeting").unwrap();
    let mut utterances = Vec::new();
    for idx in 0..=90 {
        utterances.push(u(idx as f64, "Анна", "Очередная рабочая реплика по плану."));
    }
    utterances[5] = u(5.0, "Анна", "Проверили договор от 10.04.2025 на встрече.");
    utterances[6] = u(6.0, "Борис", "Обсудили перенос раздела и регламент.");
    utterances[7] = u(7.0, "Вера", "Отложили выбор формата документа.");
    utterances[20] = u(
        20.0,
        "Собеседник 1",
        "Выступаю как юрист стороны истца по иску.",
    );
    utterances[3] = u(
        3.0,
        "Собеседник 1",
        "Требуем отклонить ходатайство ответчика.",
    );
    utterances[40] = u(
        40.0,
        "Борис",
        "Не делаем документацию и против публикации регламента.",
    );
    utterances[42] = u(42.0, "Анна", "Готовим публикацию регламента по модулю.");
    utterances[44] = u(
        44.0,
        "Собеседник 2",
        "Давай сделаем иначе и перенесём регламент.",
    );
    utterances[50] = u(
        50.0,
        "Анна",
        "Внедрили правило проверки схемы модуля для релизов команды.",
    );
    utterances[80] = u(
        80.0,
        "Анна",
        "Следующая сессия назначена на 15 мая 2026 года в 14:00.",
    );

    let pruned = text::prune_far_turn_cluster(
        vec![5, 6, 7, 80],
        "Назначить встречу на 15 мая 2026 года в 14:00",
        |t| utterances[t].text.clone(),
    );
    assert_eq!(pruned, vec![80]);

    let kept_num = text::prune_far_turn_cluster(
        vec![5, 6, 7, 80],
        "Сопоставить регламент 10.04.2025 и дату 15 мая 2026",
        |t| utterances[t].text.clone(),
    );
    assert!(
        kept_num.contains(&80),
        "turn with missing item date must survive: {kept_num:?}"
    );

    let transcript = Transcript { utterances };
    let parsed = parse::parse(
        "## Кратко\n\
         - Сторона просит отклонить ходатайство [#3]\n\
         ## Решения\n\
         - Назначить следующую сессию на 15 мая 2026 года в 14:00 [#5,#6,#7,#80]\n\
         - Внедрить правило проверки схемы модуля для релизов [#50]\n\
         ## Задачи\n\
         - Внедрить правило проверки схемы модуля для релизов команды и сервиса [#50]\n\
         - Опубликовать регламент по модулю [#42]\n",
        preset,
    )
    .unwrap();

    let mut plain_win = Vec::new();
    let mut task_win = Vec::new();
    let mut scorer = NoReranker;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        for c in candidates {
            if c.kind == VerifyKind::AttributedClaim {
                plain_win = c.window_turns.clone();
            } else if c.text.contains("Опубликовать регламент") {
                task_win = c.window_turns.clone();
            }
        }
        Ok(candidates
            .iter()
            .map(|c| {
                if c.text.contains("сесси") {
                    verdict_ok(c.id, None, None, vec![80])
                } else {
                    verdict_ok(c.id, None, None, c.window_turns.clone())
                }
            })
            .collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    assert!(
        plain_win.contains(&20),
        "окно Кратко должно найти ролевую реплику #20 в первых 60: {plain_win:?}"
    );
    assert!(
        task_win.contains(&40),
        "обратный поиск должен захватить отмену #40 перед #42: {task_win:?}"
    );
    assert!(
        task_win.contains(&44),
        "ближнее переназначение от плейсхолдера #44 должно попадать в окно: {task_win:?}"
    );
    let decs = summary
        .sections
        .iter()
        .find(|s| s.id == "decisions")
        .unwrap();
    assert!(decs.items.iter().any(|i| i.source_turns == vec![80]));
    assert!(decs.items.iter().any(|i| i.text.contains("правило")));
    let tasks = summary.sections.iter().find(|s| s.id == "tasks").unwrap();
    assert!(
        !tasks.items.iter().any(|i| i.text.contains("правило")),
        "дубль задачи при защищённом решении должен удаляться: {:?}",
        tasks.items
    );
}

#[test]
fn no_topic_blind_override_numeric_anchor_priority_and_policy_decision_dedupe() {
    let preset = crate::preset::get("meeting").unwrap();
    let mut utterances = Vec::new();
    for idx in 0..=110 {
        utterances.push(u(idx as f64, "Анна", "Очередная рабочая реплика по теме."));
    }
    utterances[18] = u(18.0, "Анна", "Но бюджет по отпуску пока не ясен.");
    utterances[22] = u(
        22.0,
        "Борис",
        "Приоритизация: ограничивать очередь в обмен на то, чтобы освободить дежурного.",
    );
    utterances[28] = u(
        28.0,
        "Собеседник 2",
        "Давай сделаем иначе по отпуску и ошибке.",
    );
    utterances[35] = u(35.0, "Анна", "Следующая сессия 10.04.2025 перенесена.");
    utterances[36] = u(36.0, "Борис", "Да, сессия от 10.04.2025 учтена.");
    utterances[37] = u(37.0, "Анна", "Прошлая сессия от 10.04.2025 закрыта.");
    utterances[95] = u(
        95.0,
        "Анна",
        "Следующая сессия назначена на 15 мая 2026 года в 14:00.",
    );

    let pruned = text::prune_far_turn_cluster(
        vec![35, 36, 37, 95],
        "Назначить следующую сессию на 15 мая 2026 года в 14:00",
        |t| utterances[t].text.clone(),
    );
    assert_eq!(pruned, vec![95]);

    let mut ranked = vec![35, 36, 37, 95];
    text::top_relevant_turns(
        &mut ranked,
        "Назначить следующую сессию на 15 мая 2026 года в 14:00",
        &utterances,
        3,
    );
    assert!(ranked.contains(&95), "ranked={ranked:?}");

    let transcript = Transcript { utterances };
    let parsed = parse::parse(
        "## Решения\n\
         - Приоритизация: ограничивать очередь в обмен на то, чтобы освободить дежурного [#22]\n\
         - Назначить следующую сессию на 15 мая 2026 года в 14:00 [#35,#36,#37,#95]\n\
         ## Задачи\n\
         - Приоритизация: ограничивать очередь чтобы освободить дежурного [#22]\n",
        preset,
    )
    .unwrap();

    let mut dec22_win = Vec::new();
    let mut scorer = NoReranker;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        for c in candidates {
            if c.text.contains("освободить") && c.kind == VerifyKind::Decision {
                dec22_win = c.window_turns.clone();
            }
        }
        Ok(candidates
            .iter()
            .map(|c| verdict_ok(c.id, None, None, c.window_turns.clone()))
            .collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    assert!(
        !dec22_win.contains(&18) && !dec22_win.contains(&28),
        "нетематические контрасты не должны засорять окно решения: {dec22_win:?}"
    );
    let decs = summary
        .sections
        .iter()
        .find(|s| s.id == "decisions")
        .unwrap();
    assert!(decs.items.iter().any(|i| i.text.contains("освободить")));
    assert!(decs
        .items
        .iter()
        .any(|i| i.text.contains("15 мая") && i.source_turns.contains(&95)));
    assert!(summary.sections.iter().all(|s| s.id != "tasks"));
}

#[test]
fn reassignment_prioritizes_na_menya_turn_and_legal_windows_keep_role_intro() {
    let preset = crate::preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Анна", "Кирилл в отпуске и не успеет сдать выгрузку."),
            u(1.0, "Собеседник 2", "Давай тогда на меня, сдам к пятнице."),
            u(2.0, "Анна", "Борис не потянет миграцию схемы."),
            u(3.0, "Вера", "Запиши на меня, беру на себя."),
            u(4.0, "Анна", "С Павла снимаем настройку стенда."),
            u(5.0, "Я", "Давай на меня, сделаю завтра."),
        ],
    };
    let parsed = parse::parse(
        "## Задачи\n\
         - Сдать выгрузку; Кто: Кирилл; Срок: к пятнице [#0]\n\
         - Провести миграцию схемы; Кто: Борис [#2]\n\
         - Настроить стенд; Кто: Павел; Срок: завтра [#4]\n",
        preset,
    )
    .unwrap();
    let mut scorer = NoReranker;
    let mut verifier = seq_verifier(vec![
        verdict_ok(0, Some("Кирилл"), Some("к пятнице"), vec![0]),
        verdict_ok(1, Some("Борис"), None, vec![2]),
        verdict_ok(2, Some("Павел"), Some("завтра"), vec![4]),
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
    let tasks = summary.sections.iter().find(|s| s.id == "tasks").unwrap();
    assert_eq!(tasks.items.len(), 3, "{:?}", tasks.items);
    assert_eq!(tasks.items[0].task.as_ref().unwrap().assignee, None);
    assert_eq!(
        tasks.items[0].task.as_ref().unwrap().deadline.as_deref(),
        Some("к пятнице")
    );
    assert!(tasks.items[0].source_turns.contains(&1));
    assert_eq!(
        tasks.items[1].task.as_ref().unwrap().assignee.as_deref(),
        Some("Вера")
    );
    assert!(tasks.items[1].source_turns.contains(&3));
    assert_eq!(
        tasks.items[2].task.as_ref().unwrap().assignee.as_deref(),
        Some("Я")
    );
    assert!(tasks.items[2].source_turns.contains(&5));

    let mut legal_utts = vec![u(
        0.0,
        "Собеседник 1",
        "Начинаем судебное заседание, стороны представьтесь.",
    )];
    for idx in 1..=20 {
        legal_utts.push(u(idx as f64, "Собеседник 2", "Рабочий обмен репликами."));
    }
    legal_utts.push(u(
        21.0,
        "Собеседник 1",
        "Следующее заседание назначается на 20 ноября в 10:30.",
    ));
    let legal_t = Transcript {
        utterances: legal_utts,
    };
    let legal_parsed = parse::parse(
        "## Решения\n- Стороны согласовали заседание на 20 ноября в 10:30 [#21]\n",
        preset,
    )
    .unwrap();
    let mut dec_win = Vec::new();
    let mut verifier2 = FnVerifier(|candidates: &[VerifyCandidate]| {
        dec_win = candidates[0].window_turns.clone();
        Ok(vec![verdict_rejected(0)])
    });
    let _ = ground_with_verifier(
        &legal_parsed,
        &legal_t,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier2,
    );
    assert!(dec_win.contains(&0), "dec_win={dec_win:?}");
}

#[test]
fn neighbor_rebuttal_and_high_bge_plain_compaction_keep_novel_nouns_verified() {
    let preset = crate::preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            u(
                0.0,
                "Собеседник 1",
                "По модулю сейчас нехватка тестовых выборок.",
            ),
            u(1.0, "Собеседник 2", "Секунду."),
            u(2.0, "Собеседник 3", "Подождите."),
            u(
                3.0,
                "Собеседник 4",
                "Нет, тестовые выборки будут готовы сегодня.",
            ),
            u(
                4.0,
                "Собеседник 1",
                "Согласовали архитектуру нового шлюза логирования.",
            ),
        ],
    };
    let parsed = parse::parse(
        "## Кратко\n\
         - Озвучена нехватка тестовых выборок по модулю [#0]\n\
         - Обсудили архитектуру нового шлюза логирования [#4]\n\
         - Обсудили презентацию архитектуры нового шлюза [#4]\n\
         ## Открытые вопросы\n\
         - Остались ли замечания по шлюзу? [#4]\n",
        preset,
    )
    .unwrap();
    let mut scorer = FnScorer(|_: &str, _: &str| 2.0);
    let mut batches: Vec<Vec<(VerifyKind, String, Vec<usize>)>> = Vec::new();
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        batches.push(
            candidates
                .iter()
                .map(|c| (c.kind, c.text.clone(), c.window_turns.clone()))
                .collect(),
        );
        Ok(candidates.iter().map(|c| verdict_rejected(c.id)).collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut scorer,
        &mut verifier,
    );
    assert_eq!(
        batches.len(),
        2,
        "вопросы и тезисы Кратко идут раздельно: {batches:?}"
    );
    assert!(batches
        .iter()
        .all(|batch| { batch.iter().all(|(k, _, _)| *k == batch[0].0) }));
    let batch = &batches
        .iter()
        .find(|batch| batch.iter().any(|(_, t, _)| t.contains("нехватка")))
        .unwrap();
    let reb = batch
        .iter()
        .find(|(_, t, _)| t.contains("нехватка"))
        .unwrap();
    assert!(
        reb.2.contains(&3),
        "окно должно включать опровержение #3: {:?}",
        reb.2
    );
    assert!(
        batch.iter().any(|(_, t, _)| t.contains("презентацию")),
        "неподтверждённое существительное обязано идти в сверку: {batch:?}"
    );
    assert!(
        !batch
            .iter()
            .any(|(_, t, _)| t.starts_with("Обсудили архитектуру")),
        "однозначный пункт Кратко с высоким BGE без новых существительных обходит LLM: {batch:?}"
    );
    let brief = summary.sections.iter().find(|s| s.id == "brief").unwrap();
    assert_eq!(brief.items.len(), 1);
    assert!(brief.items[0].text.starts_with("Обсудили архитектуру"));
}

#[test]
fn quote_in_window_accepts_verbatim_ellipsis_join_and_rejects_absent_text() {
    let utterances = vec![
        u(
            0.0,
            "Ведущая",
            "Так решение 12 декабря 2024 года. Дополнительного решения не было.",
        ),
        u(
            1.0,
            "Ведущая",
            "Значит, вам необходимо предоставить все сведения: как менялось положение. Несите справки за этот период.",
        ),
    ];
    let quote =
        |text: &str, turns: &[usize]| super::verify::quote_in_window(text, turns, &utterances);
    assert!(quote("Так решение 12 декабря 2024 года.", &[0]));
    assert!(quote("так Решение 12 Декабря 2024 Года", &[0]));
    // Модель соединяет два дословных куска многоточием: обе половины должны найтись.
    assert!(quote(
        "вам необходимо предоставить все сведения... Несите справки за этот период",
        &[1]
    ));
    assert!(quote(
        "вам необходимо предоставить все сведения… Несите справки за этот период",
        &[1]
    ));
    assert!(!quote("решение вступило в силу 12 ноября", &[0, 1]));
    assert!(!quote("", &[0]));
}

#[test]
fn confirmed_verdict_needs_quote_found_in_cited_turns() {
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Борис", "Я подготовлю отчёт к пятнице."),
            u(1.0, "Вера", "Я обновлю схему ко вторнику."),
        ],
    };
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse(
        "## Задачи\n- Подготовить отчёт; Кто: Борис; Срок: к пятнице [#0]\n\
         - Обновить схему; Кто: Вера; Срок: ко вторнику [#1]\n",
        preset,
    )
    .unwrap();
    let mut grounded = verdict_ok(0, Some("Борис"), Some("к пятнице"), vec![0]);
    grounded.quote = Some("Я подготовлю отчёт к пятнице.".into());
    let mut ungrounded = verdict_ok(0, Some("Вера"), Some("ко вторнику"), vec![1]);
    ungrounded.quote = Some("схему обновим в следующем месяце".into());
    let mut scorer = NoReranker;
    let mut verifier = seq_verifier(vec![grounded, ungrounded]);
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
    assert_eq!(tasks.items[0].confidence, Some(ItemConfidence::High));
    // Подтверждение без дословной опоры остаётся в итоге, но с низким доверием.
    assert_eq!(tasks.items[1].confidence, Some(ItemConfidence::Low));
    assert_eq!(
        tasks.items[1].confidence_note.as_deref(),
        Some("цитата сверки не найдена в опорных репликах")
    );
}

#[test]
fn unsupported_number_lowers_narrative_confidence_and_drops_actions() {
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Ведущая", "Акт вступил в силу с семнадцатого ноября."),
            u(1.0, "Борис", "Я подготовлю справки."),
        ],
    };
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse(
        "## Кратко\n- Акт вступил в силу с 17.11.2026 [#0]\n\
         ## Задачи\n- Подготовить 12 справок; Кто: Борис; Срок: срок не назван [#1]\n",
        preset,
    )
    .unwrap();
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut NoReranker,
        &mut seq_verifier(Vec::new()),
    );
    let brief: Vec<_> = summary
        .sections
        .iter()
        .filter(|s| s.id == "brief")
        .flat_map(|s| s.items.iter())
        .collect();
    assert_eq!(brief.len(), 1, "{:?}", summary.sections);
    assert_eq!(brief[0].confidence, Some(ItemConfidence::Low));
    assert!(summary.warnings.contains(&Warning::FactUnverified));
    assert!(summary.warnings.contains(&Warning::ItemsDroppedUnsupported));
    assert_eq!(summary.items_dropped, 1);
}

#[test]
fn verifier_batches_never_mix_kinds() {
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Борис", "Выделим 5 слотов."),
            u(1.0, "Анна", "Кто обновит схему?"),
        ],
    };
    let preset = crate::preset::get("meeting").unwrap();
    let parsed = parse::parse(
        "## Кратко\n- Борис предложил выделить 5 слотов [#0]\n\
         ## Открытые вопросы\n- Кто обновит схему? [#1]\n",
        preset,
    )
    .unwrap();
    let seen = std::cell::RefCell::new(Vec::new());
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        seen.borrow_mut()
            .push(candidates.iter().map(|c| c.kind).collect::<Vec<_>>());
        Ok(candidates
            .iter()
            .enumerate()
            .map(|(id, _)| verdict_ok(id, None, None, vec![0]))
            .collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        &mut NoReranker,
        &mut verifier,
    );
    let batches = seen.borrow();
    assert!(!batches.is_empty());
    assert!(
        batches
            .iter()
            .all(|kinds| kinds.windows(2).all(|pair| pair[0] == pair[1])),
        "{batches:?}"
    );
    let asked: usize = batches.iter().map(Vec::len).sum();
    assert_eq!(asked, 2, "{batches:?}");
    drop(summary);
}

#[test]
fn pre_dedupe_and_confident_lecture_skip_redundant_verifier_calls() {
    let meeting = crate::preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![u(
            0.0,
            "Анна",
            "Договорились перенести публикацию релизного пакета на четверг.",
        )],
    };
    let parsed = parse::parse(
        "## Решения\n\
         - Перенести публикацию релизного пакета на четверг [#0]\n\
         - Перенести публикацию релизного пакета на четверг. [#0]\n",
        meeting,
    )
    .unwrap();
    let mut asked = 0usize;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        asked += candidates.len();
        Ok(candidates
            .iter()
            .map(|c| verdict_ok(c.id, None, None, vec![0]))
            .collect())
    });
    let summary = ground_with_verifier(
        &parsed,
        &transcript,
        meeting,
        Detail::Normal,
        Language::Ru,
        &mut NoReranker,
        &mut verifier,
    );
    assert_eq!(asked, 1);
    assert_eq!(summary.sections[0].items.len(), 1);

    let lecture = crate::preset::get("lecture").unwrap();
    let lec_transcript = Transcript {
        utterances: vec![u(
            0.0,
            "Лектор",
            "Архитектура трансформера использует механизм внимания для контекста.",
        )],
    };
    let lec_parsed = parse::parse(
        "## Ключевые понятия\n- Трансформер опирается на механизм внимания в обработке текста [#0]\n",
        lecture,
    )
    .unwrap();
    let mut lec_asked = 0usize;
    let mut lec_scorer = FnScorer(|_: &str, _: &str| 3.0);
    let mut lec_verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        lec_asked += candidates.len();
        Ok(candidates
            .iter()
            .map(|c| verdict_ok(c.id, None, None, vec![0]))
            .collect())
    });
    let lec_summary = ground_with_verifier(
        &lec_parsed,
        &lec_transcript,
        lecture,
        Detail::Normal,
        Language::Ru,
        &mut lec_scorer,
        &mut lec_verifier,
    );
    assert_eq!(lec_asked, 0);
    assert_eq!(lec_summary.sections[0].items.len(), 1);
}
