use super::*;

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
    let mut verified_count = 0usize;
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        verified_count += candidates.len();
        Ok(candidates.iter().map(|c| verdict_rejected(c.id)).collect())
    });
    let summary = run_verified(
        "legal",
        "## Суть\n- Суд удовлетворил требование о снижении неустойки [#0,#1]\n",
        utterances.clone(),
        &mut verifier,
    );
    assert_eq!(verified_count, 1);
    assert!(summary.sections.is_empty());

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
    let mut seen_texts = Vec::new();
    let mut scorer = FnScorer(|q: &str, d: &str| {
        if q.contains("конфиг") && d.contains("конфиг") {
            -3.0
        } else if q.contains("нагрузочные") && d.contains("нагрузочные") {
            4.5
        } else {
            -6.0
        }
    });
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        seen_texts.extend(candidates.iter().map(|c| c.text.clone()));
        Ok(candidates
            .iter()
            .map(|c| {
                verdict_ok(
                    c.id,
                    None,
                    None,
                    vec![usize::from(!c.text.contains("конфиг"))],
                )
            })
            .collect())
    });
    let summary = run_verified_with(
        "meeting",
        "## Кратко\n- Борис запустил нагрузочные тесты на сервере. [#1]\n- Анна обновила конфиг стенда для сборки. [#0]\n",
        vec![
            u(0.0, "Анна", "Обновили конфиг стенда для сборки."),
            u(1.0, "Борис", "Запустили нагрузочные тесты на сервере."),
        ],
        &mut scorer,
        &mut verifier,
    );
    assert!(seen_texts.iter().any(|t| t.contains("конфиг")));
    let brief = sec_items(&summary, "brief");
    assert_eq!(brief.len(), 2);
    assert!(brief[0].text.contains("конфиг") && brief[1].text.contains("нагрузочные"));
}

#[test]
fn balanced_meeting_verifies_plain_brief_and_flags_fabricated_numbers() {
    let mut seen_kinds = Vec::new();
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        seen_kinds.extend(candidates.iter().map(|c| (c.text.clone(), c.kind)));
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
    let summary = run_verified(
        "meeting",
        "## Кратко\n\
         - Релиз перенесли на вторник с бюджетом 5 млн. [#0]\n\
         - Тестовый стенд уже полностью готов. [#1]\n\
         - Релиз запланирован на 29 августа. [#0]\n\
         ## Задачи\n\
         - Подготовить 12 справок; Кто: Борис; Срок: срок не назван [#2]\n\
         ## Открытые вопросы\n\
         - Успеет ли стенд к 3 сентября? [#1]\n",
        vec![
            u(
                0.0,
                "Анна",
                "Релиз перенесли на вторник, а бюджет 5 миллионов.",
            ),
            u(1.0, "Борис", "Тестовый стенд ещё не готов."),
            u(2.0, "Борис", "Я подготовлю справки."),
        ],
        &mut verifier,
    );
    let brief = sec_items(&summary, "brief");
    assert_eq!(brief.len(), 2);
    assert!(brief[0].text.contains("5 млн") && brief[0].confidence == Some(ItemConfidence::High));
    assert!(
        brief[1].text.contains("29 августа") && brief[1].confidence == Some(ItemConfidence::Low)
    );
    assert!(summary.warnings.contains(&Warning::FactUnverified));
    assert!(summary.warnings.contains(&Warning::ItemsDroppedUnsupported));
    assert!(seen_kinds
        .iter()
        .any(|(t, k)| t.contains("полностью готов") && *k == VerifyKind::AttributedClaim));
    assert!(seen_kinds.iter().all(|(t, _)| !t.contains("29 августа")
        && !t.contains("3 сентября")
        && !t.contains("12 справок")));
    assert!(sec_items(&summary, "questions").is_empty() && sec_items(&summary, "tasks").is_empty());
    assert_eq!(summary.items_dropped, 3);
}

#[test]
fn dialogue_window_keeps_neighbors_on_long_anchor_and_captures_task_cancel() {
    let long_anchor = format!(
        "Анна подготовит документацию модуля. {}",
        "деталь ".repeat(350)
    );
    let mut captured_window = Vec::new();
    let mut verifier = FnVerifier(|candidates: &[VerifyCandidate]| {
        captured_window = candidates[0].window_turns.clone();
        Ok(vec![verdict_rejected(0)])
    });
    let _ = run_verified(
        "meeting",
        "## Задачи\n- Подготовить документацию модуля; Кто: Анна; Срок: срок не назван [#1]\n",
        vec![
            u(0.0, "Борис", "Нам нужна актуальная документация модуля."),
            u(1.0, "Анна", &long_anchor),
            u(2.0, "Борис", "Хорошо, сделай в этом формате."),
            u(3.0, "Анна", "Нет, отменяем документацию модуля на потом."),
        ],
        &mut verifier,
    );
    for idx in [0, 1, 2, 3] {
        assert!(
            captured_window.contains(&idx),
            "missing #{idx}: {captured_window:?}"
        );
    }
}

#[test]
fn dedupe_neural_keeps_distinct_numbers_and_cap_preserves_later_quarters() {
    let mut utterances: Vec<_> = (0..20)
        .map(|idx| {
            u(
                idx as f64,
                "Анна",
                &format!("Обновили модуль {idx} на стенде сборки."),
            )
        })
        .collect();
    utterances[0].text = "Обновили модуль 0 и проверили 25 тестов на стенде.".into();
    let mut md = String::from("## Кратко\n- Проверили 25 тестов стенда. [#0]\n");
    for idx in [0usize, 5, 6, 10, 11, 16, 18] {
        md.push_str(&format!(
            "- Модуль {idx} обновлён на стенде сборки. [#{idx}]\n"
        ));
    }
    let mut scorer = FnScorer(|q: &str, d: &str| {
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
    });
    let summary = run_with_scorer("meeting", &md, utterances, &mut scorer);
    let brief = sec_items(&summary, "brief");
    assert_eq!(brief.len(), 4);
    assert!(brief.iter().any(|i| i.text.contains("25 тестов")));
    assert!(brief
        .iter()
        .any(|i| i.source_turns.iter().any(|&t| t >= 15)));
}

#[test]
fn cited_overlap_caps_bge_candidates_to_two() {
    let mut bge_calls = 0usize;
    let mut scorer = FnScorer(|_: &str, _: &str| {
        bge_calls += 1;
        3.0
    });
    let utterances: Vec<_> = (0..10)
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
