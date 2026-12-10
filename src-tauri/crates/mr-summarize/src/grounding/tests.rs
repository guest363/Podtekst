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

fn run_verified(
    preset: &str,
    output: &str,
    utterances: Vec<Utterance>,
    verifier: &mut dyn ClaimVerifier,
) -> GroundedSummary {
    let mut scorer = NoReranker;
    run_verified_with(preset, output, utterances, &mut scorer, verifier)
}

fn run_verified_with(
    preset: &str,
    output: &str,
    utterances: Vec<Utterance>,
    scorer: &mut dyn PairScorer,
    verifier: &mut dyn ClaimVerifier,
) -> GroundedSummary {
    let transcript = Transcript { utterances };
    let preset = crate::preset::get(preset).unwrap();
    let parsed = parse::parse(output, preset).unwrap();
    ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        scorer,
        verifier,
    )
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

fn sec_items<'a>(summary: &'a GroundedSummary, id: &str) -> &'a [SummaryItem] {
    summary
        .sections
        .iter()
        .find(|s| s.id == id)
        .map(|s| s.items.as_slice())
        .unwrap_or(&[])
}

fn task_meta(item: &SummaryItem) -> (Option<&str>, Option<&str>) {
    let t = item.task.as_ref().unwrap();
    (t.assignee.as_deref(), t.deadline.as_deref())
}

#[test]
fn task_morphology_and_assignee_from_text_and_speaker() {
    let summary = run(
        "meeting",
        "## Задачи\n- Обновить документацию.\n- Доделать отчёт.\n- Борис доделает отчёт до среды.\n- Отчёт подготовит Борис до пятницы.\n",
        vec![
            u(0.0, "Борис", "Обновлю документацию."),
            u(1.0, "Борис", "Доделаю отчёт."),
            u(2.0, "Борис", "Борис доделает отчёт до среды."),
            u(3.0, "Борис", "Отчёт подготовит Борис до пятницы."),
        ],
    );
    let tasks = sec_items(&summary, "tasks");
    assert_eq!(tasks.len(), 4);
    assert!(!summary.warnings.contains(&Warning::ItemsDroppedUnsupported));
    assert_eq!(task_meta(&tasks[2]), (Some("Борис"), Some("до среды")));
    assert_eq!(task_meta(&tasks[3]).0, Some("Борис"));
}

#[test]
fn deadline_grounding_guards_adjacent_and_recovers_extracted() {
    let adjacent = run(
        "meeting",
        "## Задачи\n- Подготовить отчёт; Кто: Борис; Срок: на пятницу\n",
        vec![
            u(0.0, "Борис", "Борис подготовит отчёт."),
            u(1.0, "Анна", "Встреча на пятницу перенесена."),
        ],
    );
    assert_eq!(
        task_meta(&sec_items(&adjacent, "tasks")[0]),
        (Some("Борис"), None)
    );
    assert!(adjacent.warnings.contains(&Warning::DeadlineNotStated));

    let recovered = run(
        "meeting",
        "## Задачи\n- Подготовить отчёт; Кто: не назначен; Срок: срок не назван\n",
        vec![u(0.0, "Анна", "Надо подготовить отчёт до среды.")],
    );
    let rec_task = sec_items(&recovered, "tasks")[0].task.as_ref().unwrap();
    assert_eq!(rec_task.deadline.as_deref(), Some("до среды"));
    assert_eq!(rec_task.deadline_source, DeadlineSource::Extracted);
    assert!(recovered.warnings.contains(&Warning::DeadlineRecovered));
}

#[test]
fn fallback_runs_only_when_model_output_is_empty() {
    let transcript = Transcript {
        utterances: vec![
            u(0.0, "Анна", "Решили перенести запуск на следующую неделю."),
            u(1.0, "Борис", "Борис доделает отчёт до среды."),
            u(2.0, "Вера", "Вера проверит журнал завтра."),
            u(3.0, "Анна", "Что осталось по бюджету?"),
        ],
    };
    let preset = crate::preset::get("meeting").unwrap();

    let empty = ground(
        &parse::empty(preset),
        &transcript,
        preset,
        Detail::Long,
        Language::Ru,
    );
    assert!(empty.warnings.contains(&Warning::FallbackExtracted));
    for id in ["decisions", "tasks", "questions"] {
        assert!(!sec_items(&empty, id).is_empty(), "{id}");
    }

    let partial = parse::parse(
        "## Кратко\n- Обсудили запуск.\n## Задачи\n- Подготовить отчёт; Кто: Борис; Срок: до среды\n",
        preset,
    )
    .unwrap();
    let kept = ground(&partial, &transcript, preset, Detail::Long, Language::Ru);
    assert_eq!(sec_items(&kept, "tasks").len(), 1);
    assert!(sec_items(&kept, "decisions").is_empty() && sec_items(&kept, "questions").is_empty());
    assert!(!kept.warnings.contains(&Warning::FallbackExtracted));

    let tasks_only = run(
        "meeting",
        "## Задачи\n- Подготовить отчёт; Кто: Анна; Срок: срок не назван\n",
        vec![u(0.0, "Анна", "Надо подготовить отчёт.")],
    );
    assert!(
        sec_items(&tasks_only, "brief").is_empty() && !sec_items(&tasks_only, "tasks").is_empty()
    );
    assert!(!tasks_only.warnings.contains(&Warning::BriefDerived));
}

#[test]
fn tasks_and_decisions_survive_brief_flood_and_dropped_count_matches() {
    let mut utterances = Vec::new();
    let mut brief_lines = String::from("## Кратко\n");
    for (i, word) in [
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
    ]
    .into_iter()
    .enumerate()
    {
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
    let mut output = format!("{brief_lines}## Решения\n- {decision}\n## Задачи\n");
    for t in tasks {
        output.push_str(&format!("- {t}\n"));
    }
    output.push_str(&format!("## Открытые вопросы\n- {question}\n"));
    for (idx, (spk, text)) in [
        ("Анна", decision),
        ("Борис", tasks[0]),
        ("Вера", tasks[1]),
        ("Анна", tasks[2]),
        ("Борис", tasks[3]),
        ("Анна", question),
    ]
    .into_iter()
    .enumerate()
    {
        utterances.push(u(20.0 + idx as f64, spk, text));
    }
    let summary = run("meeting", &output, utterances);
    assert_eq!(sec_items(&summary, "tasks").len(), 4);
    assert_eq!(sec_items(&summary, "decisions").len(), 1);
    assert_eq!(sec_items(&summary, "questions").len(), 1);
    assert!(sec_items(&summary, "brief").len() <= 4);
    assert!(!summary.warnings.contains(&Warning::OutputCapped));
    let kept: usize = summary.sections.iter().map(|s| s.items.len()).sum();
    assert_eq!((kept, kept + summary.items_dropped), (10, 19));
}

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
