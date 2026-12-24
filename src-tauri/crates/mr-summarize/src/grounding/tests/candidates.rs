use super::*;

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
    assert_eq!(sec_items(&summary, "brief")[0].source_turns, vec![0]);

    // Единственную короткую реплику подтверждения при отсутствии других кандидатов не затираем.
    let assent_only = run_with_scorer(
        "meeting",
        "## Решения\n- Согласовали перенос очереди сообщений [#0]\n",
        vec![u(0.0, "Борис", "Да.")],
        &mut scorer,
    );
    if let Some(it) = sec_items(&assent_only, "decisions").first() {
        assert_eq!(it.source_turns, vec![0]);
    }
}

#[test]
fn dialogue_window_captures_later_decision_rejected_turn() {
    let mut windows = Vec::new();
    let mut utterances = vec![u(0.0, "Анна", "Перенести биллинг на новый шлюз.")];
    utterances.extend((1..=6).map(|i| u(i as f64, "Вера", "Обсудили текущий статус сборки.")));
    utterances.push(u(
        7.0,
        "Борис",
        "Мы не согласовали перенос биллинга на новый шлюз.",
    ));
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        windows.extend(candidates.iter().map(|c| c.window_turns.clone()));
        Ok(candidates.iter().map(|c| verdict_rejected(c.id)).collect())
    });
    let summary = run_verified(
        "meeting",
        "## Решения\n- Перенести биллинг на новый шлюз [#0]\n",
        utterances,
        &mut verifier,
    );
    assert_eq!(windows.len(), 1);
    assert!(windows[0].contains(&7), "{:?}", windows[0]);
    assert!(sec_items(&summary, "decisions").is_empty());
}

#[test]
fn role_cue_matches_word_starts_not_substrings() {
    for (text, expected) in [
        ("Судья: рассмотрим.", true),
        ("Истец просит взыскать.", true),
        ("Ответчик возражает.", true),
        ("Меня зовут Вера, я юрист.", true),
        ("The plaintiff asks to admit.", true),
        ("Давайте обсудим историю задачи.", false),
        ("Нужно ответить на заявку.", false),
        ("Он представляет отчёт.", false),
        ("The historian listed history.", false),
    ] {
        assert_eq!(rerank::role_cue(text), expected, "{text}");
    }
}

#[test]
fn item_without_real_support_never_reaches_the_verifier() {
    // Один общий стем («нужно») в каждой реплике — не опора: окно пустое, пункт отбракован без LLM.
    let utterances = (0..8)
        .map(|i| {
            u(
                i as f64,
                "Анна",
                &format!("Нужно проверить пункт {i} и записать результат."),
            )
        })
        .collect();
    let mut asked = 0usize;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        asked += candidates.len();
        Ok(candidates
            .iter()
            .map(|c| verdict_ok(c.id, None, None, c.window_turns.clone()))
            .collect())
    });
    let summary = run_verified(
        "meeting",
        "## Решения\n- Нужно перенести запуск\n",
        utterances,
        &mut verifier,
    );
    assert_eq!(asked, 0);
    assert!(sec_items(&summary, "decisions").is_empty());
}

#[test]
fn llm_verified_full_name_negative_rule_and_surname_guards() {
    let utterances = vec![
        u(
            0.0,
            "Анна Смирнова",
            "Договорились, платформу на финише не меняем и не делаем лишних переключений.",
        ),
        u(
            1.0,
            "Иван",
            "Я подготовлю схему базы данных на следующую среду.",
        ),
        u(2.0, "Анна Смирнова", "Я проверю миграцию схемы."),
        u(3.0, "Борис Орлов", "Выделим 5 тестовых слотов."),
    ];
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        Ok(candidates
            .iter()
            .map(|c| {
                if c.kind == VerifyKind::Decision {
                    verdict_ok(c.id, None, None, vec![0])
                } else if c.text.contains("базы") {
                    verdict_ok(
                        c.id,
                        Some("Иван Гаврилов"),
                        Some("на следующую среду"),
                        vec![1],
                    )
                } else {
                    verdict_ok(c.id, Some("Анна Смирнова"), None, vec![2])
                }
            })
            .collect())
    });
    let summary = run_verified(
        "meeting",
        "## Решения\n- Не менять платформу на финише [#0]\n- Выделить 99 слотов [#3]\n\
         ## Задачи\n- Подготовить схему базы данных; Кто: Неизвестный; Срок: на следующую среду [#1]\n\
         - Проверить миграцию схемы; Кто: Анна Смирнова; Срок: срок не назван [#2]\n",
        utterances,
        &mut verifier,
    );
    let decs = sec_items(&summary, "decisions");
    assert_eq!(decs.len(), 1);
    assert!(decs[0].text.contains("Не менять платформу"));
    let tasks = sec_items(&summary, "tasks");
    assert_eq!(task_meta(&tasks[0]), (None, Some("на следующую среду")));
    assert_eq!(task_meta(&tasks[1]), (Some("Анна Смирнова"), None));
}

#[test]
fn source_turns_capped_to_three_without_duplicates() {
    let utterances: Vec<_> = (0..6)
        .map(|i| {
            u(
                i as f64,
                "Анна",
                &format!("Согласовали обновление сервиса мониторинга номер {i}."),
            )
        })
        .collect();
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
    let summary = run_verified_with(
        "meeting",
        "## Кратко\n- Обновление сервиса мониторинга [#0,#1,#2,#3,#4,#5]\n\
         ## Решения\n- Согласовали обновление сервиса мониторинга [#0,#1,#2,#3,#4,#5]\n",
        utterances,
        &mut scorer,
        &mut verifier,
    );
    for item in summary.sections.iter().flat_map(|s| &s.items) {
        assert!(item.source_turns.len() <= 3, "{:?}", item.source_turns);
        let mut dedup = item.source_turns.clone();
        dedup.sort_unstable();
        dedup.dedup();
        assert_eq!(item.source_turns, dedup);
    }
}

#[test]
fn full_name_subject_and_llm_verified_plain_avoid_spurious_low_while_catching_ordinals() {
    let utterances = vec![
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
    ];
    let plain_grounded = run(
        "meeting",
        "## Кратко\n- Анна Смирнова отметила нехватку мониторинга очередей [#0]\n",
        utterances.clone(),
    );
    assert!(!plain_grounded.warnings.contains(&Warning::FactUnverified));

    // С LLM-верификатором валидный перефраз с англицизмами сохраняет High,
    // а искажённый порядковый счёт («третьего» вместо 2) отсеивается без Low.
    let summary = run_verified(
        "meeting",
        "## Открытые вопросы\n- Борис Орлов предлагает роль Product Owner для защиты MVP [#1]\n\
         - Борис Орлов предлагает нанять третьего разработчика [#2]\n",
        utterances,
        &mut seq_verifier(vec![verdict_ok(0, None, None, vec![1])]),
    );
    let qs = sec_items(&summary, "questions");
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].confidence, Some(ItemConfidence::High));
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
    let mut scorer = FnScorer(|_: &str, doc: &str| {
        if doc.contains("Позову.") && doc.contains("архитектуру") {
            5.0
        } else {
            1.2
        }
    });
    let mut verifier = seq_verifier(vec![verdict_ok(0, None, None, Vec::new())]);
    let summary = run_verified_with(
        "meeting",
        "## Задачи\n- Позвать эксперта обсудить архитектуру; Кто: Борис Орлов [#0,#1,#2]\n",
        utterances.clone(),
        &mut scorer,
        &mut verifier,
    );
    let tasks = sec_items(&summary, "tasks");
    assert_eq!(tasks.len(), 1);
    assert!(
        !tasks[0].source_turns.contains(&1),
        "{:?}",
        tasks[0].source_turns
    );
    assert_eq!(task_meta(&tasks[0]).0, None);

    let prompt = crate::prompt::build_verify_with_nonce(
        crate::preset::get("meeting").unwrap(),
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
