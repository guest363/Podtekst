use super::*;

#[test]
fn decision_cue_detection_uses_full_source() {
    assert!(has_decision_cue(&Transcript {
        utterances: vec![u(0.0, "Анна", "Решили перенести запуск.")]
    }));
    assert!(!has_decision_cue(&Transcript {
        utterances: vec![u(0.0, "Анна", "Обсудили запуск.")]
    }));
}

#[test]
fn plain_hard_facts_flag_unverified_and_allow_sentence_starts() {
    for (item, spk, src, expect_warn) in [
        (
            "Подготовить отчёт к пятнице.",
            "Анна",
            "Обсудили запуск.",
            true,
        ),
        (
            "Подготовить отчёт к 14.11.",
            "Анна",
            "Надо подготовить отчёт.",
            true,
        ),
        (
            "Подготовить отчёт к 2025.",
            "Анна",
            "Надо подготовить отчёт в 2024 году.",
            true,
        ),
        ("Подготовит отчёт Анна.", "Борис", "Подготовит отчёт.", true),
        ("Анна подготовит отчёт.", "Анна", "Подготовит отчёт.", false),
        (
            "Пройти проверку документов.",
            "Анна",
            "Проверю документы.",
            false,
        ),
        (
            "Решили перенести запуск.",
            "Анна",
            "Договорились перенести запуск.",
            false,
        ),
        (
            "Команда закрыла проект.",
            "Анна",
            "Мы закрыли проект.",
            false,
        ),
    ] {
        let summary = run(
            "meeting",
            &format!("## Кратко\n- {item}\n"),
            vec![u(0.0, spk, src)],
        );
        assert_eq!(summary.items_dropped, 0, "{item}");
        assert!(!sec_items(&summary, "brief").is_empty(), "{item}");
        assert_eq!(
            summary.warnings.contains(&Warning::FactUnverified),
            expect_warn,
            "{item}: {:?}",
            summary.warnings
        );
    }
}

#[test]
fn unconfirmed_decisions_and_backchannels_are_removed() {
    for (preset_id, turn_text) in [
        ("meeting", "Предлагаю решение: перенести запуск."),
        ("personal", "Обсудил переход на новый график."),
    ] {
        let summary = run(
            preset_id,
            "## Решения\n- Перенести запуск.\n",
            vec![u(0.0, "Спикер 1", turn_text)],
        );
        assert!(
            summary.sections.is_empty() && summary.items_dropped == 1,
            "{preset_id}"
        );
        assert!(summary.warnings.contains(&Warning::DecisionWithoutCue));
    }

    for reply in ["Ага", "Угу", "Хорошо", "Ок"] {
        let summary = run(
            "meeting",
            "## Решения\n- Перенести релиз на пятницу. [#0,#1]\n",
            vec![
                u(0.0, "Анна", "Предлагаю перенести релиз на пятницу."),
                u(1.0, "Борис", reply),
            ],
        );
        assert!(sec_items(&summary, "decisions").is_empty(), "{reply}");
    }
}

#[test]
fn negated_utterance_and_cancelled_decision_behavior() {
    let kept = run(
        "meeting",
        "## Решения\n- Решили перенести запуск на среду. [#0]\n",
        vec![
            u(0.0, "Анна", "Решили перенести запуск на среду."),
            u(1.0, "Борис", "Сроки проверки пока не решили."),
        ],
    );
    assert_eq!(sec_items(&kept, "decisions").len(), 1);
    assert!(!kept.warnings.contains(&Warning::DecisionWithoutCue));

    let cancelled = run(
        "meeting",
        "## Решения\n- Решили перенести запуск. [#0]",
        vec![
            u(0.0, "Спикер 1", "Решили перенести запуск."),
            u(1.0, "Спикер 2", "Начинаем проверку документации."),
            u(2.0, "Спикер 1", "Перенос запуска отменили."),
        ],
    );
    assert!(cancelled.sections.is_empty());
}

#[test]
fn non_task_phrases_are_dropped_in_grounding() {
    for (task_text, src_text) in [
        (
            "Всё тогда, всем хорошего дня! Да. Да. Борис, давай я тебе наберу.",
            "Всё тогда, всем хорошего дня! Да. Да. Борис, давай я тебе наберу.",
        ),
        ("Обсудить бюджет.", "Задача: обсудить бюджет."),
        ("Подготовить отчёт.", "Не нужно готовить отчёт."),
        ("Подготовить отчёт.", "Не надо готовить отчёт."),
    ] {
        let summary = run(
            "meeting",
            &format!("## Задачи\n- {task_text}\n"),
            vec![u(0.0, "Анна", src_text)],
        );
        assert!(
            sec_items(&summary, "tasks").is_empty() && summary.items_dropped == 1,
            "{task_text}"
        );
    }
}

#[test]
fn unstated_beneficiary_and_foreign_utterance_assignee_guards() {
    let beneficiary = run(
        "meeting",
        "## Задачи\n- Подготовить отчёт для Олега.\n",
        vec![u(0.0, "Олег", "Подготовить отчёт.")],
    );
    assert!(beneficiary.sections.is_empty() && beneficiary.items_dropped == 1);

    let foreign = run(
        "meeting",
        "## Задачи\n- Подготовить отчёт; Кто: Вера\n",
        vec![
            u(0.0, "Анна", "Надо подготовить отчёт к среде."),
            u(1.0, "Анна", "Обсудили сроки."),
            u(2.0, "Анна", "Проверили план."),
            u(3.0, "Вера", "Вера проверит журнал."),
        ],
    );
    assert_eq!(task_meta(&sec_items(&foreign, "tasks")[0]).0, None);
    assert!(foreign.warnings.contains(&Warning::AssigneeNotStated));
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
    assert_eq!(
        sec_items(&summary, "tasks")[0].text,
        "Проверить логи до среды."
    );
}
