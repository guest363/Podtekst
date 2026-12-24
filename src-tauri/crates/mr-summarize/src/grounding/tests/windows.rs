use super::*;

#[test]
fn far_turn_pruning_post_anchor_priority_and_effort_estimate_guard() {
    let mut utterances: Vec<_> = (0..=60)
        .map(|idx| u(idx as f64, "Анна", "Рабочая тема спринта."))
        .collect();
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

    let mut window = Vec::new();
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        if let Some(c) = candidates.iter().find(|c| c.text.contains("интерфейса")) {
            window = c.window_turns.clone();
        }
        Ok(candidates
            .iter()
            .map(|c| verdict_ok(c.id, None, None, c.window_turns.clone()))
            .collect())
    });
    let summary = run_verified(
        "meeting",
        "## Задачи\n- Исправить ошибки интерфейса в ветке [#5,#6,#7,#55]\n- Оценка модуля импорта\n",
        utterances,
        &mut verifier,
    );
    let tasks = sec_items(&summary, "tasks");
    assert!(
        !tasks[0].source_turns.contains(&55),
        "{:?}",
        tasks[0].source_turns
    );
    assert!(window.contains(&10), "{window:?}");
    assert!(crate::extract::is_degenerate_task_text(
        "Оценка модуля импорта",
        None,
        &[]
    ));
}

#[test]
fn deadline_topic_vocative_neighbor_and_forward_cancellation() {
    let mut doc_window = Vec::new();
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        if let Some(c) = candidates.iter().find(|c| c.text.contains("документацию")) {
            doc_window = c.window_turns.clone();
        }
        Ok(candidates
            .iter()
            .map(|c| {
                verdict_ok(
                    c.id,
                    None,
                    None,
                    if c.text.contains("фильтр") {
                        vec![0, 1]
                    } else {
                        c.window_turns.clone()
                    },
                )
            })
            .collect())
    });
    let summary = run_verified(
        "meeting",
        "## Задачи\n- Реализовать фильтр исключений в модуле анализа [#0,#1]\n\
         - Доделать макеты для панели экспорта [#3]\n- Написать документацию для тестов [#4]\n",
        vec![
            u(0.0, "Я", "Проверить отчёт по разбору нужно сегодня."),
            u(1.0, "Я", "Реализовать фильтр исключений в модуле анализа."),
            u(2.0, "Я", "Так, Алиса."),
            u(3.0, "Собеседник 1", "Доделать макеты для панели экспорта."),
            u(4.0, "Борис", "Сделать тесты и написать документацию к ним."),
            u(5.0, "Анна", "Хорошо, посмотрим позже."),
            u(6.0, "Борис", "Документацию даже брать не будем, отпадает."),
        ],
        &mut verifier,
    );
    let tasks = sec_items(&summary, "tasks");
    assert_eq!(task_meta(&tasks[0]).1, None);
    assert_eq!(task_meta(&tasks[1]).0, Some("Алиса"));
    assert!(doc_window.contains(&6), "{doc_window:?}");
}

#[test]
fn reassignment_prioritizes_na_menya_turn_and_legal_windows_keep_role_intro() {
    let mut verifier = seq_verifier(vec![
        verdict_ok(0, Some("Кирилл"), Some("к пятнице"), vec![0]),
        verdict_ok(1, Some("Борис"), None, vec![2]),
        verdict_ok(2, Some("Павел"), Some("завтра"), vec![4]),
    ]);
    let summary = run_verified(
        "meeting",
        "## Задачи\n- Сдать выгрузку; Кто: Кирилл; Срок: к пятнице [#0]\n\
         - Провести миграцию схемы; Кто: Борис [#2]\n- Настроить стенд; Кто: Павел; Срок: завтра [#4]\n",
        vec![
            u(0.0, "Анна", "Кирилл в отпуске и не успеет сдать выгрузку."),
            u(1.0, "Собеседник 2", "Давай тогда на меня, сдам к пятнице."),
            u(2.0, "Анна", "Борис не потянет миграцию схемы."),
            u(3.0, "Вера", "Запиши на меня, беру на себя."),
            u(4.0, "Анна", "С Павла снимаем настройку стенда."),
            u(5.0, "Я", "Давай на меня, сделаю завтра."),
        ],
        &mut verifier,
    );
    let tasks = sec_items(&summary, "tasks");
    assert_eq!(tasks.len(), 3);
    assert_eq!(task_meta(&tasks[0]), (None, Some("к пятнице")));
    assert!(tasks[0].source_turns.contains(&1));
    assert_eq!(task_meta(&tasks[1]).0, Some("Вера"));
    assert!(tasks[1].source_turns.contains(&3));
    assert_eq!(task_meta(&tasks[2]).0, Some("Я"));
    assert!(tasks[2].source_turns.contains(&5));

    let mut legal_utts = vec![u(
        0.0,
        "Собеседник 1",
        "Начинаем судебное заседание, стороны представьтесь.",
    )];
    legal_utts.extend((1..=20).map(|i| u(i as f64, "Собеседник 2", "Рабочий обмен репликами.")));
    legal_utts.push(u(
        21.0,
        "Собеседник 1",
        "Следующее заседание назначается на 20 ноября в 10:30.",
    ));
    let mut dec_win = Vec::new();
    let mut verifier2 = FnVerifier(|candidates: &[VerifyCandidate]| {
        dec_win = candidates[0].window_turns.clone();
        Ok(vec![verdict_rejected(0)])
    });
    let _ = run_verified(
        "meeting",
        "## Решения\n- Стороны согласовали заседание на 20 ноября в 10:30 [#21]\n",
        legal_utts,
        &mut verifier2,
    );
    assert!(dec_win.contains(&0), "{dec_win:?}");
}

#[test]
fn neighbor_rebuttal_and_high_bge_plain_compaction_keep_novel_nouns_verified() {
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
    let summary = run_verified_with(
        "meeting",
        "## Кратко\n- Озвучена нехватка тестовых выборок по модулю [#0]\n\
         - Обсудили архитектуру нового шлюза логирования [#4]\n\
         - Обсудили презентацию архитектуры нового шлюза [#4]\n\
         ## Открытые вопросы\n- Остались ли замечания по шлюзу? [#4]\n",
        vec![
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
        &mut scorer,
        &mut verifier,
    );
    assert_eq!(batches.len(), 2);
    assert!(batches
        .iter()
        .all(|b| b.iter().all(|(k, _, _)| *k == b[0].0)));
    let claim_batch = batches
        .iter()
        .find(|b| b.iter().any(|(_, t, _)| t.contains("нехватка")))
        .unwrap();
    assert!(claim_batch
        .iter()
        .find(|(_, t, _)| t.contains("нехватка"))
        .unwrap()
        .2
        .contains(&3));
    assert!(claim_batch
        .iter()
        .any(|(_, t, _)| t.contains("презентацию")));
    assert!(!claim_batch
        .iter()
        .any(|(_, t, _)| t.starts_with("Обсудили архитектуру")));
    let brief = sec_items(&summary, "brief");
    assert_eq!(brief.len(), 1);
    assert!(brief[0].text.starts_with("Обсудили архитектуру"));
}

#[test]
fn quote_in_window_accepts_verbatim_ellipsis_join_and_rejects_absent_text() {
    let t0 = "Так решение 12 декабря 2024 года. Дополнительного решения не было.";
    let t1 = "Значит, вам необходимо предоставить все сведения: как менялось положение. Несите справки за этот период.";
    assert!(super::verify::quote_in_window_text(
        "Так решение 12 декабря 2024 года.",
        t0
    ));
    assert!(super::verify::quote_in_window_text(
        "так Решение 12 Декабря 2024 Года",
        t0
    ));
    // Модель соединяет два дословных куска многоточием: обе половины должны найтись.
    assert!(super::verify::quote_in_window_text(
        "вам необходимо предоставить все сведения... Несите справки за этот период",
        t1
    ));
    assert!(super::verify::quote_in_window_text(
        "вам необходимо предоставить все сведения… Несите справки за этот период",
        t1
    ));
    assert!(!super::verify::quote_in_window_text(
        "решение вступило в силу 12 ноября",
        &format!("{t0} {t1}")
    ));
    assert!(!super::verify::quote_in_window_text("", t0));
}

#[test]
fn confirmed_verdict_needs_quote_found_in_cited_turns() {
    let grounded = VerifyVerdict {
        quote: Some("Я подготовлю отчёт к пятнице.".into()),
        ..verdict_ok(0, Some("Борис"), Some("к пятнице"), vec![0])
    };
    let ungrounded = VerifyVerdict {
        quote: Some("схему обновим в следующем месяце".into()),
        ..verdict_ok(0, Some("Вера"), Some("ко вторнику"), vec![1])
    };
    let mut verifier = seq_verifier(vec![grounded, ungrounded]);
    let summary = run_verified(
        "meeting",
        "## Задачи\n- Подготовить отчёт; Кто: Борис; Срок: к пятнице [#0]\n- Обновить схему; Кто: Вера; Срок: ко вторнику [#1]\n",
        vec![
            u(0.0, "Борис", "Я подготовлю отчёт к пятнице."),
            u(1.0, "Вера", "Я обновлю схему ко вторнику."),
        ],
        &mut verifier,
    );
    let tasks = sec_items(&summary, "tasks");
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0].confidence, Some(ItemConfidence::High));
    // Подтверждение без дословной опоры остаётся в итоге, но с низким доверием.
    assert_eq!(tasks[1].confidence, Some(ItemConfidence::Low));
    assert_eq!(
        tasks[1].confidence_note.as_deref(),
        Some("цитата сверки не найдена в опорных репликах")
    );
}

#[test]
fn pre_dedupe_and_confident_lecture_skip_redundant_verifier_calls() {
    let mut asked = 0usize;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        asked += candidates.len();
        Ok(candidates
            .iter()
            .map(|c| verdict_ok(c.id, None, None, vec![0]))
            .collect())
    });
    let summary = run_verified(
        "meeting",
        "## Решения\n- Перенести публикацию релизного пакета на четверг [#0]\n- Перенести публикацию релизного пакета на четверг. [#0]\n",
        vec![u(0.0, "Анна", "Договорились перенести публикацию релизного пакета на четверг.")],
        &mut verifier,
    );
    assert_eq!(asked, 1);
    assert_eq!(summary.sections[0].items.len(), 1);

    let mut lec_asked = 0usize;
    let mut lec_scorer = FnScorer(|_: &str, _: &str| 3.0);
    let mut lec_verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        lec_asked += candidates.len();
        Ok(candidates
            .iter()
            .map(|c| verdict_ok(c.id, None, None, vec![0]))
            .collect())
    });
    let lec_summary = run_verified_with(
        "lecture",
        "## Ключевые понятия\n- Трансформер опирается на механизм внимания в обработке текста [#0]\n",
        vec![u(0.0, "Лектор", "Архитектура трансформера использует механизм внимания для контекста.")],
        &mut lec_scorer,
        &mut lec_verifier,
    );
    assert_eq!(lec_asked, 0);
    assert_eq!(lec_summary.sections[0].items.len(), 1);
}
