use super::*;

#[test]
fn conditional_deadline_is_rejected_while_verifier_null_recovers_named_subject() {
    let preset = crate::preset::get("meeting").unwrap();
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Анна", "Что там со сборкой?"),
            u(1.0, "Я", "Макс исправит конфиг если успеет закрыть ветку."),
        ],
    };
    let parsed = crate::structured::parse_single_pass_json(
        preset,
        Language::Ru,
        &transcript.utterances,
        r#"{"decisions":[],"tasks":[{"action":"Макс исправит конфиг сборки","who":"Макс","due":"если успеет закрыть","turns":[1]}],"sections":[]}"#,
    )
    .unwrap();
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        Ok(candidates
            .iter()
            .map(|c| VerifyVerdict {
                deadline: Some("если успеет закрыть".into()),
                ..verdict_ok(c.id, None, None, vec![1])
            })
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
    assert_eq!(
        task_meta(&sec_items(&summary, "tasks")[0]),
        (Some("Макс"), None)
    );
}

#[test]
fn brief_survives_rejected_decision_and_cross_section_dedups_cleanly() {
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
    let summary = run_verified(
        "meeting",
        "## Кратко\n- Оценили перенос базы в два дня. [#0]\n- Стороны обсудили подготовку отчёта. [#1]\n\
         ## Решения\n- Оценили перенос базы в два дня. [#0]\n- Провести вводный разбор по инструментам. [#2,#3]\n\
         - Проводить еженедельную синхронизацию команды в офисе. [#4,#5]\n\
         ## Задачи\n- Провести вводный разбор по инструментам; Кто: Мария [#2,#3]\n\
         - Проводить еженедельную синхронизацию команды в офисе [#4,#5]\n\
         ## Открытые вопросы\n- Стороны обсудили подготовку отчёта. [#1]\n",
        vec![
            u(0.0, "Анна", "Оценили перенос базы в два дня."),
            u(1.0, "Борис", "Да, договорились и запускаем."),
            u(2.0, "Виктор", "Надо провести вводный разбор по инструментам."),
            u(3.0, "Мария", "Я сделаю вводный разбор для команды."),
            u(4.0, "Анна", "Проводить еженедельную синхронизацию команды в офисе."),
            u(5.0, "Борис", "Договорились, правило еженедельной синхронизации фиксируем."),
        ],
        &mut verifier,
    );
    assert!(sec_items(&summary, "brief")
        .iter()
        .any(|i| i.text.contains("перенос базы")));
    let decs = sec_items(&summary, "decisions");
    assert!(decs.iter().any(|i| i.text.contains("синхронизацию")));
    assert!(!decs.iter().any(|i| i.text.contains("вводный разбор")));
    let tasks = sec_items(&summary, "tasks");
    assert_eq!(tasks.len(), 1);
    assert!(tasks[0].text.contains("вводный разбор"));
    assert!(sec_items(&summary, "questions").is_empty());
}

#[test]
fn verbatim_repeat_across_narrative_sections_keeps_the_first_copy() {
    let summary = run(
        "legal",
        "## Суть\n- Товар был с браком. [#2]\n\
         ## Стороны и роли\n- Истец считает расчёт неустойки завышенным. [#1]\n\
         ## Факты и доводы\n- Истец считает расчёт неустойки завышенным. [#1]\n- Ответчик указал на брак товара. [#2]\n",
        vec![
            u(0.0, "Судья", "Рассмотрим расчёт неустойки."),
            u(1.0, "Истец", "Расчёт неустойки представляется завышенным."),
            u(2.0, "Ответчик", "Товар был с браком."),
        ],
    );
    let count = |text: &str| {
        summary
            .sections
            .iter()
            .map(|s| s.items.iter().filter(|i| i.text.contains(text)).count())
            .sum::<usize>()
    };
    assert_eq!(count("завышенным"), 1, "{:?}", summary.sections);
    assert_eq!(count("брак"), 2);
    assert_eq!(sec_items(&summary, "parties").len(), 1);
}

#[test]
fn task_assignee_guards_ya_delegation_recovers_vocative_party_and_far_deadline() {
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
    utterances.extend((5..=14).map(|i| u(i as f64, "Собеседник 2", "Продолжаем общую повестку.")));
    utterances.push(u(
        15.0,
        "Собеседник 1",
        "Давайте назначим на следующую среду.",
    ));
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
                } else {
                    vec![3]
                };
                verdict_ok(c.id, assignee, None, turns)
            })
            .collect())
    });
    let summary = run_verified(
        "meeting",
        "## Задачи\n- Подготовить схему отчёта [#0]\n- Сделать заглушку экрана [#1]\n\
         - Истец представить справки по доходам [#3]\n- Провести обучающий разбор; Кто: Борис [#4,#15]\n",
        utterances,
        &mut verifier,
    );
    let tasks = sec_items(&summary, "tasks");
    assert_eq!(task_meta(&tasks[0]).0, Some("Алиса"));
    assert_eq!(task_meta(&tasks[1]).0, None);
    assert_eq!(task_meta(&tasks[2]).0, Some("Истец"));
    assert_eq!(task_meta(&tasks[3]).1, Some("на следующую среду"));
}

#[test]
fn cross_section_condition_plain_intro_and_decision_merge() {
    let mut utterances: Vec<_> = (0..=15)
        .map(|i| u(i as f64, "Анна", "Прочие пункты рабочей повестки."))
        .collect();
    utterances[0] = u(
        0.0,
        "Анна",
        "Перенесли публикацию модуля при закрытии замечаний.",
    );
    utterances[1] = u(
        1.0,
        "Собеседник 1",
        "Как представитель ответчика подтверждаю подачу акта.",
    );
    utterances[13] = u(
        13.0,
        "Собеседник 1",
        "Обновили шлюз и интерфейс модуля в текущем цикле.",
    );
    utterances[14] = u(
        14.0,
        "Анна",
        "Внедрили правило проверки схемы для всей команды.",
    );
    utterances[15] = u(
        15.0,
        "Анна",
        "Следующая сессия 15 мая в 14:00, сессия проходит в закрытом формате.",
    );
    let mut verified_brief = false;
    let mut brief_has_intro = false;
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
                verdict_ok(
                    c.id,
                    None,
                    None,
                    if c.text.contains("сесси") {
                        vec![15]
                    } else {
                        c.window_turns.clone()
                    },
                )
            })
            .collect())
    });
    let summary = run_verified(
        "meeting",
        "## Кратко\n- Обновили шлюз API и модуль в текущем цикле [#13]\n\
         ## Решения\n- Перенести публикацию модуля (условие: при закрытии замечаний) [#0]\n\
         - Внедрить правило проверки схемы для всей команды [#14]\n\
         - Назначить следующую сессию на 15 мая в 14:00 [#15]\n\
         - Следующая сессия проходит в закрытом формате [#15]\n\
         ## Задачи\n- Внедрить правило проверки схемы для всей команды; Кто: Анна [#14]\n\
         ## Открытые вопросы\n- Перенести публикацию модуля на следующей неделе [#0]\n",
        utterances,
        &mut verifier,
    );
    assert!(verified_brief && brief_has_intro);
    let decs = sec_items(&summary, "decisions");
    assert!(decs.iter().any(|i| i.text.contains("правило")));
    let session: Vec<_> = decs.iter().filter(|i| i.text.contains("сесси")).collect();
    assert_eq!(session.len(), 1);
    assert!(session[0].text.contains("15 мая") && session[0].text.contains("закрытом"));
    assert!(sec_items(&summary, "tasks").is_empty() && sec_items(&summary, "questions").is_empty());
}

#[test]
fn numeric_cluster_priority_backward_override_and_topic_window_isolation() {
    let mut utterances: Vec<_> = (0..=85)
        .map(|i| u(i as f64, "Анна", "Очередная рабочая реплика по плану."))
        .collect();
    utterances[3] = u(
        3.0,
        "Собеседник 1",
        "Требуем отклонить ходатайство ответчика.",
    );
    utterances[5] = u(5.0, "Анна", "Проверили договор от 10.04.2025 на встрече.");
    utterances[6] = u(6.0, "Борис", "Обсудили перенос раздела и регламент.");
    utterances[7] = u(7.0, "Вера", "Отложили выбор формата документа.");
    utterances[18] = u(18.0, "Анна", "Но бюджет по отпуску пока не ясен.");
    utterances[20] = u(
        20.0,
        "Собеседник 1",
        "Выступаю как юрист стороны истца по иску.",
    );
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
    utterances[80] = u(
        80.0,
        "Анна",
        "Следующая сессия назначена на 15 мая 2026 года в 14:00.",
    );

    let (mut plain_win, mut task_win, mut dec22_win) = (Vec::new(), Vec::new(), Vec::new());
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        for c in candidates {
            if c.kind == VerifyKind::AttributedClaim {
                plain_win = c.window_turns.clone();
            } else if c.text.contains("Опубликовать регламент") {
                task_win = c.window_turns.clone();
            } else if c.text.contains("освободить") {
                dec22_win = c.window_turns.clone();
            }
        }
        Ok(candidates
            .iter()
            .map(|c| {
                verdict_ok(
                    c.id,
                    None,
                    None,
                    if c.text.contains("сесси") {
                        vec![80]
                    } else {
                        c.window_turns.clone()
                    },
                )
            })
            .collect())
    });
    let summary = run_verified(
        "meeting",
        "## Кратко\n- Сторона просит отклонить ходатайство [#3]\n\
         ## Решения\n- Назначить следующую сессию на 15 мая 2026 года в 14:00 [#5,#6,#7,#80]\n\
         - Приоритизация: ограничивать очередь в обмен на то, чтобы освободить дежурного [#22]\n\
         ## Задачи\n- Опубликовать регламент по модулю [#42]\n",
        utterances,
        &mut verifier,
    );
    assert!(plain_win.contains(&20), "{plain_win:?}");
    assert!(
        task_win.contains(&40) && task_win.contains(&44),
        "{task_win:?}"
    );
    assert!(
        !dec22_win.contains(&18) && !dec22_win.contains(&28),
        "{dec22_win:?}"
    );
    assert!(sec_items(&summary, "decisions")
        .iter()
        .any(|i| i.source_turns == vec![80]));
}
