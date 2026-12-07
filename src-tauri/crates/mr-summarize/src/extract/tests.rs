use super::*;
use crate::{preset, text::Utterance};

fn transcript(texts: &[(&str, &str)]) -> Transcript {
    Transcript {
        utterances: texts
            .iter()
            .enumerate()
            .map(|(i, (speaker, text))| Utterance {
                start: i as f64,
                end: i as f64 + 1.0,
                speaker: speaker.to_string(),
                text: text.to_string(),
            })
            .collect(),
    }
}

#[test]
fn extracts_tasks_assignees_and_deadlines() {
    let t = transcript(&[
        ("Анна", "Решили перенести запуск на следующую неделю."),
        ("Борис", "Борис доделает отчёт до среды."),
        ("Вера", "Вера проверит журнал завтра."),
        ("Анна", "Анна обновит документацию к пятнице."),
        ("Борис", "Я подготовлю план."),
        ("Анна", "Что осталось по бюджету?"),
    ]);
    let found = candidates(&t, preset::get("meeting").unwrap());
    let tasks: Vec<_> = found
        .iter()
        .filter(|c| c.section_id == "tasks")
        .map(|c| (c.item.text.as_str(), c.item.task.as_ref().unwrap()))
        .collect();
    assert_eq!(tasks.len(), 4);
    assert_eq!(tasks[0].1.assignee.as_deref(), Some("Борис"));
    assert_eq!(tasks[0].1.deadline.as_deref(), Some("до среды"));
    assert_eq!(tasks[1].1.assignee.as_deref(), Some("Вера"));
    assert_eq!(tasks[1].1.deadline.as_deref(), Some("завтра"));
    assert_eq!(tasks[2].1.assignee.as_deref(), Some("Анна"));
    assert_eq!(tasks[2].1.deadline.as_deref(), Some("к пятнице"));
    assert_eq!(tasks[3].1.assignee.as_deref(), Some("Борис"));
    assert!(tasks[3].1.deadline.is_none());
    assert!(found.iter().any(|c| c.section_id == "decisions"));
    assert!(found.iter().any(|c| c.section_id == "questions"));
}

#[test]
fn synthetic_meeting_tightening() {
    let t = transcript(&[
        ("Анна", "Коллеги, начинаем."),
        ("Борис", "Я считаю, что можно встроить отчёт в план."),
        ("Анна", "Цель встречи — согласовать запуск."),
        ("Анна", "Решили перенести запуск на следующую неделю."),
        (
            "Анна",
            "Тогда договорились. Итоги: запуск, подсказки, журнал.",
        ),
        ("Борис", "Борис обновит экран до вторника."),
        ("Вера", "Нужно доработать три подсказки."),
        ("Вера", "А я обновлю подсказки до четверга. Срок — четверг…"),
        (
            "Анна",
            "Проверку на телефоне беру на себя до пятницы. Сделаю вместе с публикацией.",
        ),
        (
            "Спикер 1",
            "После публикации нужно проверить журнал ошибок. Это задача без срока",
        ),
        (
            "Борис",
            "Убедиться, что если модель не скачана, пользователь видит кнопку — Кто: Борис",
        ),
        ("Анна", "Ещё вопрос: нужен ли новый сервер? Пока не решили."),
        ("Анна", "Обсудили запуск и сроки."),
    ]);
    let found = candidates(&t, preset::get("meeting").unwrap());
    let tasks: Vec<_> = found.iter().filter(|c| c.section_id == "tasks").collect();
    assert_eq!(
        tasks.len(),
        4,
        "{:?}",
        tasks.iter().map(|c| &c.item.text).collect::<Vec<_>>()
    );
    let meta: Vec<_> = tasks
        .iter()
        .map(|c| {
            let task = c.item.task.as_ref().unwrap();
            (
                c.item.text.as_str(),
                task.assignee.as_deref(),
                task.deadline.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        meta,
        vec![
            (
                "Борис обновит экран до вторника.",
                Some("Борис"),
                Some("до вторника")
            ),
            (
                "Обновить подсказки до четверга.",
                Some("Вера"),
                Some("до четверга")
            ),
            (
                "Проверить на телефоне до пятницы.",
                Some("Анна"),
                Some("до пятницы")
            ),
            (
                "После публикации нужно проверить журнал ошибок.",
                None,
                None
            ),
        ]
    );
    for task in &tasks {
        let text = task.item.text.to_lowercase();
        assert!(!text.contains("коллеги"), "{text}");
        assert!(!text.contains("я считаю"), "{text}");
        assert!(!text.contains("цель"), "{text}");
        assert!(!text.contains("убедиться"), "{text}");
        assert!(!text.contains("пользователь"), "{text}");
    }
    assert_eq!(
        tasks
            .iter()
            .filter(|c| c.item.text.to_lowercase().contains("подсказ"))
            .count(),
        1,
        "дубли подсказок: {:?}",
        tasks.iter().map(|c| &c.item.text).collect::<Vec<_>>()
    );
    let decisions: Vec<_> = found
        .iter()
        .filter(|c| c.section_id == "decisions")
        .collect();
    assert_eq!(decisions.len(), 1);
    assert!(decisions[0].item.text.contains("Решили перенести"));
    assert!(!decisions[0].item.text.to_lowercase().contains("итоги"));
    let questions: Vec<_> = found
        .iter()
        .filter(|c| c.section_id == "questions")
        .collect();
    assert_eq!(questions.len(), 1);
    assert!(questions[0].item.text.contains("Ещё вопрос"));
    assert!(!decisions.iter().any(|c| c.item.text.contains("вопрос")));
}

#[test]
fn task_requires_action_verb_not_just_need() {
    let t = transcript(&[
        ("Анна", "Нужно больше времени на обсуждение."),
        ("Борис", "Надо подготовить отчёт."),
        ("Вера", "Обсудили задачи на неделю."),
    ]);
    let found = candidates(&t, preset::get("meeting").unwrap());
    let tasks: Vec<_> = found.iter().filter(|c| c.section_id == "tasks").collect();
    assert_eq!(tasks.len(), 1);
    assert!(tasks[0].item.text.contains("подготовить"));
}

#[test]
fn first_person_uses_speaker_unless_placeholder() {
    let t = transcript(&[
        ("Борис", "Я подготовлю план."),
        ("Спикер 1", "Я проверю отчёт."),
    ]);
    let found = candidates(&t, preset::get("meeting").unwrap());
    let tasks: Vec<_> = found.iter().filter(|c| c.section_id == "tasks").collect();
    assert_eq!(tasks.len(), 2);
    assert_eq!(
        tasks[0].item.task.as_ref().unwrap().assignee.as_deref(),
        Some("Борис")
    );
    assert!(tasks[1].item.task.as_ref().unwrap().assignee.is_none());
}

#[test]
fn fallback_task_text_strips_discourse_markers() {
    assert_eq!(
        clean_task_text("Тогда я доделаю отчёт.", None),
        "Доделать отчёт."
    );
    assert_eq!(
        clean_task_text("А я обновлю подсказки до четверга.", None),
        "Обновить подсказки до четверга."
    );
    assert_eq!(
        clean_task_text("Это моя задача: проверить отчёт.", None),
        "Проверить отчёт."
    );
    assert_eq!(
        clean_task_text("Я подготовлю план, сделаю вместе с публикацией", None),
        "Подготовить план"
    );
    assert_eq!(
        clean_task_text("Борис обновит экран до вторника.", None),
        "Борис обновит экран до вторника."
    );
    assert_eq!(
        clean_task_text(
            "Проверку на телефоне беру на себя до пятницы. Сделаю вместе с публикацией.",
            Some("до пятницы")
        ),
        "Проверить на телефоне до пятницы."
    );
    assert_eq!(
        clean_task_text(
            "Обновить подсказки до четверга. Срок — четверг…",
            Some("до четверга")
        ),
        "Обновить подсказки до четверга."
    );
    assert_eq!(
        clean_task_text(
            "После публикации нужно проверить журнал ошибок. Это задача без срока",
            None
        ),
        "После публикации нужно проверить журнал ошибок."
    );
}

#[test]
fn naberu_is_not_a_commitment() {
    let normalized = text::normalize("Я тебе наберу.");
    assert_eq!(task_kind("Я тебе наберу.", &normalized, &[]), None);
}

#[test]
fn closing_small_talk_is_not_a_task() {
    let t = transcript(&[
        (
            "Анна",
            "Всё тогда, всем хорошего дня! Да. Да. Борис, давай я тебе наберу.",
        ),
        ("Анна", "Борис, давай я тебе наберу."),
    ]);
    let found = candidates(&t, preset::get("meeting").unwrap());
    assert!(
        found.iter().all(|c| c.section_id != "tasks"),
        "{:?}",
        found.iter().map(|c| &c.item.text).collect::<Vec<_>>()
    );
}

#[test]
fn object_key_deduplicates_hints_tasks() {
    assert_eq!(
        task_object_key("Нужно доработать три подсказки."),
        task_object_key("Обновить подсказки до четверга.")
    );
    assert_ne!(
        task_object_key("Борис обновит экран до вторника."),
        task_object_key("Надо заполнить журнал.")
    );
}

#[test]
fn need_assignee_requires_label_or_adjacent_action() {
    let known = vec!["Вера".to_string(), "Борис".to_string()];
    assert_eq!(
        assignee_for(
            "Вере отчёт нужно подготовить.",
            None,
            Some("Анна"),
            &known,
            TaskKind::Need
        ),
        None,
        "имя упомянуто, но не рядом с действием"
    );
    assert_eq!(
        assignee_for(
            "Вере нужно подготовить отчёт.",
            None,
            Some("Анна"),
            &known,
            TaskKind::Need
        )
        .as_deref(),
        Some("Вера")
    );
    assert_eq!(
        assignee_for(
            "Подготовить отчёт; Кто: Борис",
            None,
            Some("Анна"),
            &known,
            TaskKind::Need
        )
        .as_deref(),
        Some("Борис")
    );
}

#[test]
fn task_kind_rejects_discussion_and_negations() {
    for text in [
        "Обсудить бюджет.",
        "Предлагаю подготовить отчёт.",
        "Можно обновить документацию.",
        "Не нужно готовить отчёт.",
        "Не надо проверять журнал.",
    ] {
        let normalized = crate::text::normalize(text);
        assert_eq!(
            task_kind(text, &normalized, &[]),
            None,
            "ложная задача: {text}"
        );
    }
    let normalized = crate::text::normalize("Надо подготовить отчёт.");
    assert_eq!(
        task_kind("Надо подготовить отчёт.", &normalized, &[]),
        Some(TaskKind::Need)
    );
}

#[test]
fn objectless_commitment_is_not_a_task() {
    assert_eq!(
        task_object_key("Возьму, я думаю, сегодня сделаю."),
        None,
        "«думаю» не должно считаться объектом задачи"
    );
    let t = transcript(&[("Анна", "Возьму, я думаю, сегодня сделаю.")]);
    let found = candidates(&t, preset::get("meeting").unwrap());
    assert!(
        found.iter().all(|c| c.section_id != "tasks"),
        "{:?}",
        found.iter().map(|c| &c.item.text).collect::<Vec<_>>()
    );
}

#[test]
fn english_first_person_and_need_are_tasks() {
    let t = transcript(&[
        ("Bob", "I will update the report by Friday."),
        ("Ann", "We need to check the budget tomorrow."),
    ]);
    let found = candidates(&t, preset::get("meeting").unwrap());
    let tasks: Vec<_> = found.iter().filter(|c| c.section_id == "tasks").collect();
    assert_eq!(
        tasks.len(),
        2,
        "{:?}",
        tasks.iter().map(|c| &c.item.text).collect::<Vec<_>>()
    );
    assert_eq!(
        tasks[0].item.task.as_ref().unwrap().assignee.as_deref(),
        Some("Bob")
    );
    assert_eq!(
        tasks[0].item.task.as_ref().unwrap().deadline.as_deref(),
        Some("by Friday")
    );
    assert_eq!(
        tasks[1].item.task.as_ref().unwrap().deadline.as_deref(),
        Some("tomorrow")
    );
}

#[test]
fn person_matches_handles_inflections_without_false_collisions() {
    for (a, b) in [
        ("Вера", "Вере"),
        ("Борис", "Борису"),
        ("Анна Петрова", "Анне"),
        ("Анна Петрова", "Анне Петровой"),
        ("Сергей", "Сергеем"),
        ("Павел", "Павлу"),
        ("Лев", "Льву"),
    ] {
        assert!(person_matches(a, b), "{a} != {b}");
    }
    for (a, b) in [
        ("Александр", "Алексей"),
        ("Владимир", "Владислав"),
        ("Мария", "Марина"),
        ("Валерий", "Валентин"),
        ("Иван", "Иванов"),
        ("Михаил", "Михайлов"),
        ("Анна Петрова", "Анна Смирнова"),
        ("Вера", "версия"),
    ] {
        assert!(!person_matches(a, b), "ложное совпадение {a} == {b}");
    }
    assert!(person_matches("Макс", "Максим"));
    assert!(person_matches("Анна", "Анну"));
    assert!(person_matches("Роман", "Роману"));
    assert!(person_matches("Истец", "Истцу"));
    assert!(person_matches("Я", "Я"));
}

#[test]
fn validate_assignee_handles_diminutive_lowercase_party_and_speaker_ya() {
    assert_eq!(
        validate_assignee_in_window("Макс", "макс обновит конфиг сборки", &["Я"], &[]).as_deref(),
        Some("Макс")
    );
    assert_eq!(
        validate_assignee_in_window("Анна", "Анне подготовить дизайн", &[], &[]).as_deref(),
        Some("Анна")
    );
    assert_eq!(
        validate_assignee_in_window(
            "Истец",
            "истцу представить выписку до пятницы",
            &["Собеседник 1"],
            &[]
        )
        .as_deref(),
        Some("Истец")
    );
    assert_eq!(
        validate_assignee_in_window(
            "Собеседник 1",
            "Собеседник 1 проверит отчёт",
            &["Собеседник 1"],
            &[]
        ),
        None
    );
    assert_eq!(
        validate_assignee_in_window(
            "Первый спикер",
            "Первый спикер проверит отчёт",
            &["Спикер 1"],
            &[]
        ),
        None
    );
    assert_eq!(
        validate_assignee_in_window(
            "Speaker_01",
            "Speaker_01 checks build",
            &["Speaker_01"],
            &[]
        ),
        None
    );
    assert_eq!(
        validate_assignee_in_window("Я", "я проверю отчёт", &["Я"], &[]).as_deref(),
        Some("Я")
    );
    assert_eq!(
        validate_assignee_in_window("Я", "я проверю отчёт", &["Анна"], &[]),
        None
    );
    assert_eq!(
        validate_assignee_in_window("Команда", "команда проверит сборку", &[], &[]),
        None
    );
    assert_eq!(
        validate_assignee_in_window("Иван Гаврилов", "Иван проверит сборку", &["Иван"], &[]),
        None
    );
}

#[test]
fn assignee_from_task_text_recovers_subject_without_catching_verbs() {
    assert_eq!(
        assignee_from_task_text(
            "Макс исправляет сборку",
            "макс исправит сборку",
            &["Я"],
            &[]
        )
        .as_deref(),
        Some("Макс")
    );
    assert_eq!(
        assignee_from_task_text(
            "Истцу представить расчёт",
            "истцу представить расчёт",
            &["Собеседник 1"],
            &[]
        )
        .as_deref(),
        Some("Истцу")
    );
    assert_eq!(
        assignee_from_task_text(
            "Обновить документацию",
            "обновить документацию",
            &["Анна"],
            &[]
        ),
        None
    );
}

#[test]
fn diminutive_and_degenerate_task_guards_work() {
    assert!(person_matches("Борис", "Борису"));
    assert_eq!(
        validate_assignee_in_window("Анну", "Анна настроит сборку", &["Анна"], &[]).as_deref(),
        Some("Анна")
    );
    assert!(is_degenerate_task_text("Анна", Some("Анна"), &["Анна"]));
    assert!(is_degenerate_task_text(
        "Анна Смирнова",
        None,
        &["Анна Смирнова"]
    ));
    assert!(!is_degenerate_task_text(
        "Анна обновит схему",
        Some("Анна"),
        &["Анна"]
    ));
    assert!(has_first_person_commitment(
        "Я научу команду работать с формой"
    ));
    assert!(!has_first_person_commitment("Ты как сделаешь сразу напиши"));
    assert!(!has_first_person_commitment(
        "В разделе там по-моему я обновила"
    ));
    assert!(!has_first_person_commitment(
        "Допустим я принимаю решение по ветке"
    ));
    assert!(!has_first_person_commitment("Я узнаю детали завтра"));
    assert!(!has_first_person_commitment("Я подумаю над этим модулем"));
    assert!(!has_first_person_commitment("Я спрошу у коллег"));
    assert!(!has_first_person_commitment("Я уточню график выпуска"));
    assert!(!has_first_person_commitment("Я точно знаю этот формат"));
    assert_eq!(
        validate_assignee_in_window("Я", "Я узнаю детали у них", &["Я"], &[]),
        None
    );
    assert_eq!(
        validate_assignee_in_window("Я", "Ты проверь конфиг", &["Я"], &[]),
        None
    );
    assert_eq!(
        validate_assignee_in_window("Я", "Я научу команду сборке", &["Я"], &[]).as_deref(),
        Some("Я")
    );
    assert_eq!(
        assignee_from_task_text(
            "Истец предоставить суду справки",
            "Истец должен представить справки",
            &["Судья"],
            &[]
        )
        .as_deref(),
        Some("Истец")
    );
    assert_eq!(
        vocative_assignee_in_turns(
            &[0],
            &[Utterance {
                start: 0.0,
                end: 1.0,
                speaker: "Я".into(),
                text: "Так, Алиса, подготовь схему модуля".into(),
            }],
            &[],
        )
        .as_deref(),
        Some("Алиса")
    );
    assert_eq!(
        vocative_assignee_in_turns(
            &[0],
            &[Utterance {
                start: 0.0,
                end: 1.0,
                speaker: "Я".into(),
                text: "Саш, проверь доступ на стенд".into(),
            }],
            &[],
        )
        .as_deref(),
        Some("Саш")
    );
}

#[test]
fn clean_handles_expanding_unicode_casefold_and_first_person_respects_negation() {
    let cleaned = super::clean::clean_task_text("İstanbul, проверьте стенд, как-то так.", None);
    assert!(cleaned.contains("İstanbul"));
    assert!(!has_first_person_commitment(
        "Не на меня, я не готов это брать."
    ));
    assert!(!has_first_person_commitment(
        "Я не беру на себя подготовку отчёта."
    ));
}
