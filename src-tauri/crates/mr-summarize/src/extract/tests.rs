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
        let lower = task.item.text.to_lowercase();
        for forbidden in ["коллеги", "я считаю", "цель", "убедиться", "пользователь"]
        {
            assert!(!lower.contains(forbidden), "{lower}");
        }
    }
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
fn fallback_task_text_strips_discourse_markers_and_keeps_unicode_casefold() {
    for (raw, deadline, expected) in [
        ("Тогда я доделаю отчёт.", None, "Доделать отчёт."),
        (
            "А я обновлю подсказки до четверга.",
            None,
            "Обновить подсказки до четверга.",
        ),
        ("Это моя задача: проверить отчёт.", None, "Проверить отчёт."),
        (
            "Я подготовлю план, сделаю вместе с публикацией",
            None,
            "Подготовить план",
        ),
        (
            "Борис обновит экран до вторника.",
            None,
            "Борис обновит экран до вторника.",
        ),
        (
            "Проверку на телефоне беру на себя до пятницы. Сделаю вместе с публикацией.",
            Some("до пятницы"),
            "Проверить на телефоне до пятницы.",
        ),
        (
            "Обновить подсказки до четверга. Срок — четверг…",
            Some("до четверга"),
            "Обновить подсказки до четверга.",
        ),
        (
            "После публикации нужно проверить журнал ошибок. Это задача без срока",
            None,
            "После публикации нужно проверить журнал ошибок.",
        ),
    ] {
        assert_eq!(clean_task_text(raw, deadline), expected, "{raw}");
    }
    assert!(clean_task_text("İstanbul, проверьте стенд, как-то так.", None).contains("İstanbul"));
}

#[test]
fn closing_small_talk_and_objectless_commitment_are_not_tasks() {
    let small_talk = transcript(&[
        (
            "Анна",
            "Всё тогда, всем хорошего дня! Да. Да. Борис, давай я тебе наберу.",
        ),
        ("Анна", "Борис, давай я тебе наберу."),
    ]);
    assert!(candidates(&small_talk, preset::get("meeting").unwrap())
        .iter()
        .all(|c| c.section_id != "tasks"));

    assert_eq!(task_object_key("Возьму, я думаю, сегодня сделаю."), None);
    let objectless = transcript(&[("Анна", "Возьму, я думаю, сегодня сделаю.")]);
    assert!(candidates(&objectless, preset::get("meeting").unwrap())
        .iter()
        .all(|c| c.section_id != "tasks"));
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
fn dedupe_tasks_prefers_higher_score_for_same_object() {
    let candidate = |text: &str, turn: usize| Candidate {
        section_id: "tasks".to_string(),
        item: SummaryItem {
            text: text.to_string(),
            role: SectionRole::Task,
            task: None,
            source_turns: vec![turn],
            confidence: None,
            confidence_note: None,
        },
    };
    let deduped = dedupe_tasks(vec![
        (candidate("Обновить подсказки до четверга.", 0), 2),
        (candidate("Нужно доработать три подсказки.", 1), 5),
        (candidate("Проверить журнал ошибок.", 2), 1),
    ]);
    assert_eq!(deduped.len(), 2);
    assert_eq!(deduped[0].item.source_turns, vec![1]);
    assert_eq!(deduped[1].item.source_turns, vec![2]);
}

#[test]
fn need_assignee_requires_label_or_adjacent_action() {
    let known = vec!["Вера".to_string(), "Борис".to_string()];
    for (text, expected) in [
        ("Вере отчёт нужно подготовить.", None),
        ("Вере нужно подготовить отчёт.", Some("Вера")),
        ("Подготовить отчёт; Кто: Борис", Some("Борис")),
    ] {
        assert_eq!(
            assignee_for(text, None, Some("Анна"), &known, TaskKind::Need).as_deref(),
            expected,
            "{text}"
        );
    }
}

#[test]
fn task_kind_rejects_discussion_negations_and_naberu() {
    for text in [
        "Обсудить бюджет.",
        "Предлагаю подготовить отчёт.",
        "Можно обновить документацию.",
        "Не нужно готовить отчёт.",
        "Не надо проверять журнал.",
        "Я тебе наберу.",
    ] {
        let normalized = crate::text::normalize(text);
        assert_eq!(task_kind(text, &normalized, &[]), None, "{text}");
    }
    let normalized = crate::text::normalize("Надо подготовить отчёт.");
    assert_eq!(
        task_kind("Надо подготовить отчёт.", &normalized, &[]),
        Some(TaskKind::Need)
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
    assert_eq!(tasks.len(), 2);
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
        ("Макс", "Максим"),
        ("Анна", "Анну"),
        ("Роман", "Роману"),
        ("Истец", "Истцу"),
        ("Я", "Я"),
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
        assert!(!person_matches(a, b), "{a} == {b}");
    }
}

#[test]
fn validate_assignee_and_subject_recovery_work() {
    for (cand, text, speakers, expected) in [
        (
            "Макс",
            "макс обновит конфиг сборки",
            &["Я"][..],
            Some("Макс"),
        ),
        ("Анна", "Анне подготовить дизайн", &[][..], Some("Анна")),
        ("Анну", "Анна настроит сборку", &["Анна"][..], Some("Анна")),
        (
            "Истец",
            "истцу представить выписку до пятницы",
            &["Собеседник 1"][..],
            Some("Истец"),
        ),
        (
            "Собеседник 1",
            "Собеседник 1 проверит отчёт",
            &["Собеседник 1"][..],
            None,
        ),
        (
            "Первый спикер",
            "Первый спикер проверит отчёт",
            &["Спикер 1"][..],
            None,
        ),
        (
            "Speaker_01",
            "Speaker_01 checks build",
            &["Speaker_01"][..],
            None,
        ),
        ("Я", "я проверю отчёт", &["Я"][..], Some("Я")),
        ("Я", "Я узнаю детали у них", &["Я"][..], None),
        ("Я", "Ты проверь конфиг", &["Я"][..], None),
        ("Я", "Я научу команду сборке", &["Я"][..], Some("Я")),
        ("Я", "я проверю отчёт", &["Анна"][..], None),
        ("Команда", "команда проверит сборку", &[][..], None),
        ("Иван Гаврилов", "Иван проверит сборку", &["Иван"][..], None),
    ] {
        assert_eq!(
            validate_assignee_in_window(cand, text, speakers, &[]).as_deref(),
            expected,
            "{cand} in {text}"
        );
    }

    for (task_text, win_text, speakers, expected) in [
        (
            "Макс исправляет сборку",
            "макс исправит сборку",
            &["Я"][..],
            Some("Макс"),
        ),
        (
            "Истцу представить расчёт",
            "истцу представить расчёт",
            &["Собеседник 1"][..],
            Some("Истцу"),
        ),
        (
            "Истец предоставить суду справки",
            "Истец должен представить справки",
            &["Судья"][..],
            Some("Истец"),
        ),
        (
            "Обновить документацию",
            "обновить документацию",
            &["Анна"][..],
            None,
        ),
    ] {
        assert_eq!(
            assignee_from_task_text(task_text, win_text, speakers, &[]).as_deref(),
            expected,
            "{task_text}"
        );
    }
}

#[test]
fn degenerate_tasks_first_person_commitments_and_vocatives() {
    for (text, speaker, expected) in [
        ("Анна", Some("Анна"), true),
        ("Анна Смирнова", None, true),
        ("Анна обновит схему", Some("Анна"), false),
    ] {
        assert_eq!(
            is_degenerate_task_text(text, speaker, &[text]),
            expected,
            "{text}"
        );
    }

    for (text, expected) in [
        ("Я научу команду работать с формой", true),
        ("Ты как сделаешь сразу напиши", false),
        ("В разделе там по-моему я обновила", false),
        ("Допустим я принимаю решение по ветке", false),
        ("Я узнаю детали завтра", false),
        ("Я подумаю над этим модулем", false),
        ("Я спрошу у коллег", false),
        ("Я уточню график выпуска", false),
        ("Я точно знаю этот формат", false),
        ("Не на меня, я не готов это брать.", false),
        ("Я не беру на себя подготовку отчёта.", false),
    ] {
        assert_eq!(has_first_person_commitment(text), expected, "{text}");
    }

    for (text, expected) in [
        ("Так, Алиса, подготовь схему модуля", Some("Алиса")),
        ("Саш, проверь доступ на стенд", Some("Саш")),
    ] {
        let turns = [Utterance {
            start: 0.0,
            end: 1.0,
            speaker: "Я".into(),
            text: text.into(),
        }];
        assert_eq!(
            vocative_assignee_in_turns(&[0], &turns, &[]).as_deref(),
            expected,
            "{text}"
        );
    }
}
