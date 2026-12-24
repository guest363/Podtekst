use super::*;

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
    assert_eq!(
        summary
            .sections
            .iter()
            .find(|s| s.id == "decisions")
            .unwrap()
            .title,
        "Decisions"
    );
    let tasks = summary.sections.iter().find(|s| s.id == "tasks").unwrap();
    assert_eq!(tasks.title, "Tasks");
    assert_eq!(task_meta(&tasks.items[0]), (Some("Bob"), Some("by Friday")));
    assert!(summary.sections.iter().all(|s| s.title != "Задачи"));
}

#[test]
fn deterministic_verification_rejects_proposals_and_unrelated_numbers() {
    let summary = run(
        "meeting",
        "## Решения\n- Перенести запуск. [#0,#1]\n- Купить 80 лицензий. [#2]\n- Выделить 99 мест. [#5]\n## Задачи\n- Проверить журнал; Кто: Спикер 9; Срок: до среды [#3]",
        vec![
            u(0.0, "Спикер 1", "Предлагаю перенести запуск."),
            u(1.0, "Спикер 2", "Да, согласовано."),
            u(2.0, "Спикер 1", "Предлагаю купить 8 лицензий."),
            u(3.0, "Спикер 2", "Завтра проверю журнал."),
            u(4.0, "Спикер 2", "На складе 80 коробок."),
            u(5.0, "Спикер 1", "Решили выделить 9 мест."),
        ],
    );
    let decisions = sec_items(&summary, "decisions");
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].text, "Перенести запуск.");
    assert_eq!(decisions[0].source_turns, vec![0, 1]);
    let task_item = &sec_items(&summary, "tasks")[0];
    assert_eq!(task_item.source_turns, vec![3]);
    assert_eq!(task_meta(task_item), (None, Some("Завтра")));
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
        "## Сделано\n\
         - Спикер 1 проверил микрофон и динамики, принял участие в обсуждении [#0]\n\
         - Борис завершил проверку модуля отчётов [#2]\n\
         ## Блокеры и риски\n\
         - Не работает подключение к звонку, требуется новая ссылка для участия в совещании [#1]\n\
         - Уточнение доступа к стенду для Веры не требуется, доступ уже есть [#3]\n",
        vec![
            u(0.0, "Спикер 1", "Микрофон и динамики работают."),
            u(1.0, "Спикер 2", "Не получается подключиться по ссылке."),
            u(2.0, "Борис", "Я завершил проверку модуля отчётов."),
            u(3.0, "Вера", "Доступ к стенду уже есть."),
        ],
    );
    assert_eq!(summary.sections.len(), 1);
    assert_eq!(summary.sections[0].id, "done");
    let done = &summary.sections[0].items;
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].text, "Борис завершил проверку модуля отчётов");
    assert_eq!(done[0].source_turns, vec![2]);
    assert!(summary.items_dropped >= 3);
}

#[test]
fn neural_scorer_ranks_salience_drops_unsupported_and_attaches_source_turns() {
    let mut scorer = FnScorer(|q: &str, d: &str| {
        if q.contains("выдумка") {
            -6.0
        } else if q.contains("нагрузочные") && d.contains("нагрузочные") {
            4.5
        } else if q.contains("дизайн") && d.contains("дизайну") {
            1.0
        } else if q.contains("автотесты") && d.contains("автотесты") {
            4.0
        } else {
            -5.0
        }
    });
    let summary = run_with_scorer(
        "scrum",
        "## В работе\n\
         - Анна ведёт правки по дизайну. [#0]\n\
         - Полная выдумка без опоры в тексте. [#0]\n\
         - Борис не успевает завершить нагрузочные тесты сервиса. [#1]\n\
         ## Задачи\n\
         - Написать автотесты; Кто: Вера; Срок: до пятницы [#2]\n",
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
    let in_progress = sec_items(&summary, "in_progress");
    assert_eq!(in_progress.len(), 2);
    assert!(in_progress[0].text.contains("дизайну") && in_progress[0].source_turns == vec![0]);
    assert!(
        in_progress[1].text.contains("нагрузочные тесты") && in_progress[1].source_turns == vec![1]
    );
    assert_eq!(sec_items(&summary, "tasks")[0].source_turns, vec![2]);
}

#[test]
fn hide_empty_false_and_ignore_chatter_false_preserve_items_without_spurious_warnings() {
    let mut custom = preset::get("meeting").unwrap().clone();
    custom.kind = crate::preset::PresetKind::Custom;
    custom.ignore_chatter = false;
    custom.hide_empty = false;
    let sec = |id: &'static str, ru: &'static str, role| crate::preset::SectionSpec {
        id: id.into(),
        title_ru: ru.into(),
        title_en: id.into(),
        hint: "".into(),
        role,
    };
    custom.sections = vec![
        sec("sec_1", "Договорённости", SectionRole::Decision),
        sec("sec_2", "Факты", SectionRole::Plain),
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
        &Transcript { utterances },
        &custom,
        Detail::Normal,
        Language::Ru,
    );
    assert_eq!(grounded.sections.len(), 2);
    assert_eq!(grounded.sections[0].items[0].text, "не обсуждалось");
    assert!(
        !grounded.warnings.contains(&Warning::DecisionWithoutCue)
            && !grounded.warnings.contains(&Warning::FactUnverified)
    );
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
    let tasks = sec_items(&summary, "tasks");
    assert_eq!(tasks.len(), 2);
    assert_eq!(task_meta(&tasks[0]), (Some("Анна"), Some("до среды")));
    assert_eq!(task_meta(&tasks[1]), (Some("Борис"), Some("к пятнице")));
}
