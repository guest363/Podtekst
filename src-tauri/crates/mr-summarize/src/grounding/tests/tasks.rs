use super::*;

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
