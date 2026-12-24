use super::*;

#[test]
fn targeted_verifier_audits_invented_fields_and_strips_ungrounded_condition() {
    let mut verifier = seq_verifier(vec![
        verdict_ok(0, None, None, vec![3]),
        verdict_ok(0, Some("Кирилл"), Some("к вечеру среды"), vec![0, 1]),
        verdict_ok(1, Some("Фантом"), Some("12.05.2025"), vec![2]),
    ]);
    let summary = run_verified(
        "meeting",
        "## Решения\n- Перенести релиз на вторник (условие: до конца спринта) [#3]\n\
         ## Задачи\n- Прогнать нагрузочный тест; Кто: Кирилл; Срок: к вечеру среды [#0,#1]\n\
         - Проверить договор; Кто: Фантом; Срок: 12.05.2025 [#2]\n",
        vec![
            u(0.0, "Анна", "Кирилл, сможешь прогнать нагрузочный тест?"),
            u(1.0, "Кирилл", "Без проблем, к вечеру среды будет готово."),
            u(2.0, "Анна", "Проверь договор от 12.05.2025."),
            u(3.0, "Анна", "Согласовали перенос релиза на вторник."),
        ],
        &mut verifier,
    );
    assert_eq!(
        sec_items(&summary, "decisions")[0].text,
        "Перенести релиз на вторник"
    );
    let tasks = sec_items(&summary, "tasks");
    assert_eq!(tasks.len(), 2);
    assert_eq!(
        task_meta(&tasks[0]),
        (Some("Кирилл"), Some("к вечеру среды"))
    );
    assert_eq!(tasks[0].source_turns, vec![0, 1]);
    // Пост-аудит отбрасывает выдуманного исполнителя и дату документа «от ...».
    assert_eq!(task_meta(&tasks[1]), (None, None));
}

#[test]
fn verifier_rejects_fabricated_questions_misattributed_claims_and_external_cases() {
    let mut verifier = seq_verifier(vec![
        verdict_rejected(0),
        verdict_rejected(1),
        verdict_rejected(2),
    ]);
    let summary = run_verified(
        "meeting",
        "## Кратко\n- Борис предложил бухгалтерии отвечать за выплаты [#0,#1]\n\
         ## Задачи\n- Сделать прототип; Кто: Вера [#2]\n\
         ## Открытые вопросы\n- Нужно ли регулярно обновлять методику? [#2]\n",
        vec![
            u(0.0, "Анна", "Нужно чтобы бухгалтерия отвечала за выплаты."),
            u(1.0, "Борис", "На самом деле отвечаю я."),
            u(
                2.0,
                "Вера",
                "На конференции рассказали кейс: у них аналитик должен сделать прототип.",
            ),
        ],
        &mut verifier,
    );
    assert!(summary.sections.is_empty() && summary.items_dropped == 3);
}

#[test]
fn parse_verdicts_json_handles_compact_and_wrapped_arrays() {
    let parsed = parse_verdicts_json(
        r#"[{"id":0,"status":"confirmed","assignee":"Борис","deadline":"до среды","turns":[1,2]},{"id":1,"status":"rejected","assignee":null,"deadline":null,"turns":[]}]"#,
    )
    .unwrap();
    assert_eq!(parsed.len(), 2);
    assert!(parsed[0].confirmed && !parsed[1].confirmed);
    assert_eq!(parsed[0].assignee.as_deref(), Some("Борис"));
    assert_eq!(parsed[0].turns, vec![1, 2]);

    let unc = parse_verdicts_json(
        r#"[{"id":0,"status":"uncertain","assignee":null,"deadline":null,"turns":[3],"note":"пограничное согласие"}]"#,
    )
    .unwrap();
    assert!(
        !unc[0].confirmed
            && unc[0].uncertain
            && unc[0].note.as_deref() == Some("пограничное согласие")
    );

    let single = parse_verdicts_json(
        r#"{"status":"confirmed","assignee":null,"deadline":"до среды","turns":[4],"note":null}"#,
    )
    .unwrap();
    assert_eq!(single.len(), 1);
    assert!(single[0].confirmed && single[0].id == 0 && single[0].turns == vec![4]);
    assert_eq!(single[0].deadline.as_deref(), Some("до среды"));
}

#[test]
fn batch_mismatch_and_err_trigger_single_item_reverify_and_miss_marks_low() {
    let utterances = vec![
        u(0.0, "Борис", "Борис обновит конфиг сборки."),
        u(1.0, "Анна", "Хорошо."),
        u(2.0, "Вера", "Анна подготовит чеклист проверки."),
        u(3.0, "Анна", "Да, беру чеклист."),
        u(4.0, "Анна", "Ок."),
        u(5.0, "Борис", "Аудит бюджета пройдёт до 20 ноября."),
        u(6.0, "Анна", "Договорились перенести релиз на среду."),
        u(7.0, "Анна", "Согласовали новый формат журналов."),
    ];
    let md = "## Решения\n- Решили перенести релиз на среду [#6]\n- Согласовали новый формат журналов [#7]\n\
              ## Задачи\n- Обновить конфиг сборки; Кто: Борис; Срок: до 20 ноября [#0,#5]\n\
              - Подготовить чеклист проверки; Кто: Анна; Срок: сейчас [#2,#3]\n";

    let mut calls = 0usize;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        calls += 1;
        if candidates.len() > 1 {
            return if candidates[0].kind == VerifyKind::Decision {
                Err("batch json fail".into())
            } else {
                Ok(vec![verdict_ok(
                    0,
                    Some("Анна"),
                    Some("до 20 ноября"),
                    vec![0, 5],
                )])
            };
        }
        let c = &candidates[0];
        if c.kind == VerifyKind::Decision {
            Ok(vec![verdict_ok(
                0,
                None,
                None,
                c.window_turns.iter().copied().take(1).collect(),
            )])
        } else if c.text.contains("конфиг") {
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
    let summary = run_verified("meeting", md, utterances.clone(), &mut verifier);
    assert_eq!(calls, 6);
    assert_eq!(sec_items(&summary, "decisions").len(), 2);
    let tasks = sec_items(&summary, "tasks");
    assert_eq!(tasks.len(), 2);
    assert_eq!(task_meta(&tasks[0]), (Some("Борис"), None));
    assert_eq!(tasks[0].confidence, Some(ItemConfidence::High));
    assert_eq!(task_meta(&tasks[1]), (Some("Анна"), None));
    assert_eq!(tasks[1].confidence, Some(ItemConfidence::Low));
    assert_eq!(tasks[1].confidence_note.as_deref(), Some("нет точной даты"));

    let mut fail_verifier = FnVerifier(|_: &[VerifyCandidate]| Err("verifier unavailable".into()));
    let missed = run_verified("meeting", md, utterances, &mut fail_verifier);
    for sec_id in ["decisions", "tasks"] {
        let items = sec_items(&missed, sec_id);
        assert!(!items.is_empty(), "{sec_id}");
        assert_eq!(items[0].confidence, Some(ItemConfidence::Low));
        assert_eq!(
            items[0].confidence_note.as_deref(),
            Some("ответ сверки пропущен — проверьте опорные реплики")
        );
    }
}

#[test]
fn verifier_fallback_deadline_respects_local_window() {
    let mut utterances: Vec<_> = (0..=10)
        .map(|i| {
            u(
                i as f64,
                "Борис",
                "Разбираем прочий пункт квартальной повестки.",
            )
        })
        .collect();
    utterances[0] = u(0.0, "Анна", "Нужно обновить сертификаты доступа.");
    utterances.push(u(11.0, "Анна", "Отчёт по складу сдадим до пятницы."));
    let summary = run_verified(
        "meeting",
        "## Задачи\n- Обновить сертификаты доступа; Кто: Анна [#0]\n",
        utterances,
        &mut seq_verifier(vec![verdict_ok(0, Some("Анна"), None, vec![0, 11])]),
    );
    assert_eq!(task_meta(&sec_items(&summary, "tasks")[0]).1, None);
}
