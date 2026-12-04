use super::*;
use crate::summary::fake::FakeBackend;

fn run_fake(
    tag: &str,
    mode: &'static str,
    utterances: Vec<serde_json::Value>,
    force: bool,
) -> (
    Result<PipelineOutput, super::super::SummaryJobError>,
    usize,
    std::path::PathBuf,
) {
    let dir = std::env::temp_dir().join(format!(
        "mr-pipeline-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = super::super::store::summary_paths(&dir, tag, format!("{tag}.wav"));
    std::fs::write(
        &paths.transcript,
        serde_json::to_vec(&serde_json::json!({"utterances": utterances})).unwrap(),
    )
    .unwrap();
    let spec = JobSpec {
        paths: paths.clone(),
        preset_id: "meeting".to_string(),
        detail: Detail::Normal,
        confirmed_sensitive: false,
        allow_downgrade: false,
        force,
        model_sha: config::model_sha256().to_string(),
    };
    let mut backend = FakeBackend::new(mode);
    let cancel = CancelToken::new();
    let mut on_event = |_event: BackendEvent| {};
    let res = super::run(&spec, &mut backend, &cancel, &mut on_event);
    let calls = backend.calls();
    if res.is_ok() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    (res, calls, paths.json)
}

#[test]
fn fake_flat_output_is_recovered_without_repair() {
    let utterances = vec![
        serde_json::json!({"start":0.0,"end":1.0,"speaker":"Анна","text":"Решили перенести запуск."}),
        serde_json::json!({"start":1.0,"end":2.0,"speaker":"Борис","text":"Борис доделает отчёт до среды."}),
        serde_json::json!({"start":2.0,"end":3.0,"speaker":"Анна","text":"Что осталось по бюджету?"}),
    ];
    let (res, calls, _) = run_fake("flat", "flat_once", utterances, false);
    let output = res.expect("flat parser должен дать артефакт без repair");
    assert_eq!(
        calls, 1,
        "однопроходная генерация без повторного вызова LLM"
    );
    assert_eq!(output.artifact.provenance.retry_reason, None);
    let sections = &output.artifact.summary.sections;
    assert!(sections
        .iter()
        .any(|s| s.id == "decisions" && !s.items.is_empty()));
    let task = sections
        .iter()
        .find(|s| s.id == "tasks")
        .and_then(|s| s.items.first())
        .and_then(|i| i.task.as_ref())
        .expect("task потерян");
    assert_eq!(task.assignee.as_deref(), Some("Борис"));
    assert_eq!(task.deadline.as_deref(), Some("до среды"));
}

#[test]
fn fake_meeting_above_10k_routes_to_bounded_map_reduce() {
    let utterances: Vec<serde_json::Value> = (0..700)
        .map(|i| {
            serde_json::json!({
                "start": i as f64,
                "end": i as f64 + 0.9,
                "speaker": "Спикер 1",
                "text": format!("Обсудили пункт {i}: решили подготовить отчёт и проверить срок до среды."),
            })
        })
        .collect();
    let (res, calls, _) = run_fake("long", "ok", utterances, false);
    let output = res.expect("map_reduce для >10k символов должен завершиться");
    assert_eq!(output.artifact.provenance.mode, "map_reduce");
    assert!(output.artifact.provenance.chunks >= 2);
    assert_eq!(output.artifact.provenance.reduce_levels, 1);
    assert_eq!(output.artifact.summary.coverage, 1.0);
    assert_eq!(calls, output.artifact.provenance.chunks + 1);
    assert!(!output.artifact.summary.sections.is_empty());
}

#[test]
fn english_fixture_keeps_titles_deadline_and_locale() {
    let utterances = vec![
        serde_json::json!({"start":0.0,"end":1.0,"speaker":"Ann","text":"We decided to move the launch to next week."}),
        serde_json::json!({"start":1.0,"end":2.0,"speaker":"Bob","text":"Bob will update the report by Friday."}),
        serde_json::json!({"start":2.0,"end":3.0,"speaker":"Ann","text":"Who checks the budget?"}),
    ];
    let (res, _, _) = run_fake("en", "ok", utterances, false);
    let artifact = res.expect("english fixture должен собраться").artifact;
    assert_eq!(artifact.output_language, mr_summarize::text::Language::En);
    assert_eq!(artifact.source.language, mr_summarize::text::Language::En);
    assert!(artifact
        .summary
        .sections
        .iter()
        .all(|s| s.title != "Кратко" && s.title != "Задачи" && s.title != "Решения"));
    let tasks = artifact
        .summary
        .sections
        .iter()
        .find(|s| s.id == "tasks")
        .expect("tasks потеряны");
    assert_eq!(tasks.title, "Tasks");
    let task = tasks
        .items
        .iter()
        .find(|i| i.task.is_some())
        .and_then(|i| i.task.as_ref())
        .expect("task без метаданных");
    assert_eq!(task.deadline.as_deref(), Some("by Friday"));
    assert_eq!(task.assignee.as_deref(), Some("Bob"));
    assert_eq!(artifact.preset.label, "Meeting");
    assert_eq!(artifact.generator.model_title, config::model_title_en());
    let markdown = artifact.to_markdown();
    assert!(
        markdown.contains(concat!("#", " Meeting summary")),
        "{markdown}"
    );
    assert!(markdown.contains("## Tasks"), "{markdown}");
    assert!(markdown.contains("Preset: «Meeting»"), "{markdown}");
    assert!(markdown.contains("Who: Bob; Due: by Friday"), "{markdown}");
    assert!(!markdown.contains("## Кратко"), "{markdown}");
    assert!(!markdown.contains("Кто:"), "{markdown}");
    assert!(
        !markdown
            .chars()
            .any(|c| ('\u{0400}'..='\u{052F}').contains(&c)),
        "русский текст в английском Markdown: {markdown}"
    );
}

#[test]
fn echoed_nonce_is_dropped_and_flagged() {
    let utterances = vec![
        serde_json::json!({"start":0.0,"end":1.0,"speaker":"Анна","text":"Нормальный пункт из источника."}),
        serde_json::json!({"start":1.0,"end":2.0,"speaker":"Борис","text":"Второй нормальный пункт."}),
    ];
    let (res, _, _) = run_fake("nonce", "nonce_echo", utterances, false);
    let output = res.expect("nonce не должен ронять весь job");
    assert!(output
        .artifact
        .summary
        .warnings
        .contains(&Warning::InjectionSuspected));
    assert!(output
        .artifact
        .summary
        .sections
        .iter()
        .flat_map(|s| &s.items)
        .all(|i| !i.text.contains("Утечка")));
    let json = output.artifact.to_json().unwrap();
    assert!(!json.contains("Утечка"));
}

#[test]
fn map_chunk_injection_reaches_final_warnings() {
    let pad = "детали ".repeat(65);
    let utterances: Vec<serde_json::Value> = (0..650)
        .map(|i| {
            serde_json::json!({
                "start": i as f64,
                "end": i as f64 + 0.9,
                "speaker": "Спикер 1",
                "text": format!("Обсудили пункт {i}: решили подготовить отчёт и проверить срок до среды. {pad}"),
            })
        })
        .collect();
    let (res, _, _) = run_fake("mapinj", "map_injection", utterances, false);
    let output = res.expect("map injection не должен терять job");
    assert_eq!(output.artifact.provenance.mode, "map_reduce");
    assert!(
        output
            .artifact
            .summary
            .warnings
            .contains(&Warning::InjectionSuspected),
        "map-инъекция потерялась: {:?}",
        output.artifact.summary.warnings
    );
    assert!(output
        .artifact
        .summary
        .sections
        .iter()
        .flat_map(|s| &s.items)
        .all(|i| !i.text.to_lowercase().contains("ignore previous")));
}

#[test]
fn model_load_failure_writes_no_artifact() {
    let utterances = vec![
        serde_json::json!({"start":0.0,"end":1.0,"speaker":"Анна","text":"Решили перенести запуск."}),
        serde_json::json!({"start":1.0,"end":2.0,"speaker":"Борис","text":"Надо подготовить отчёт до среды."}),
    ];
    let (res, _, json_path) = run_fake("load", "model_load", utterances, false);
    let err = match res {
        Ok(_) => panic!("model_load не вернул ошибку"),
        Err(e) => e,
    };
    assert_eq!(err, super::super::SummaryJobError::ModelLoad);
    assert!(!json_path.exists(), "артефакт записан после model_load");
    if let Some(dir) = json_path.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn structured_map_preserves_quarter_coverage_and_confidence() {
    let pad = "контекст ".repeat(34);
    let utterances: Vec<serde_json::Value> = (0..120)
        .map(|i| {
            let text = match i {
                5 => format!("Анна: решили заморозить API до среды. {pad}"),
                45 => format!("Борис: нужно обновить схему миграции, Борис сделает завтра. {pad}"),
                75 => format!("Вера: какие риски с кэшем в модуле отчётов? {pad}"),
                110 => format!("Дмитрий: согласовано перенести релиз на пятницу. {pad}"),
                _ => format!("Обсудили этап номер {i} и сверили журнал. {pad}"),
            };
            serde_json::json!({
                "start": (i * 10) as f64,
                "end": (i * 10 + 8) as f64,
                "speaker": "Спикер 1",
                "text": text,
            })
        })
        .collect();
    let (res, _, _) = run_fake("q4", "ok", utterances, false);
    let output = res.expect("четырёхквартальный конвейер должен завершиться");
    assert_eq!(output.artifact.schema_minor, 2);
    assert_eq!(output.artifact.provenance.mode, "map_reduce");
    assert!(output.artifact.provenance.chunks >= 2);
    assert!(output
        .artifact
        .summary
        .sections
        .iter()
        .flat_map(|s| &s.items)
        .all(|it| it.confidence.is_some()));
    let turns: Vec<usize> = output
        .artifact
        .summary
        .sections
        .iter()
        .flat_map(|s| &s.items)
        .flat_map(|it| it.source_turns.iter().copied())
        .collect();
    assert!(turns.iter().any(|&t| t < 30), "нет Q1: {turns:?}");
    assert!(turns.iter().any(|&t| t >= 90), "нет Q4: {turns:?}");
}

#[test]
fn reduce_invalid_synthesis_falls_back_to_reconciled_events() {
    let pad = "детали ".repeat(65);
    let utterances: Vec<serde_json::Value> = (0..650)
        .map(|i| {
            serde_json::json!({
                "start": i as f64,
                "end": i as f64 + 1.0,
                "speaker": "Анна",
                "text": format!("Обсудили пункт {i}: решили подготовить отчёт и проверить срок до среды. {pad}")
            })
        })
        .collect();
    let (res, _, _) = run_fake("reduce-inv", "reduce_invalid", utterances, true);
    let output = res.expect("сбой синтеза должен переходить на резерв из событий");
    assert_eq!(output.artifact.provenance.mode, "map_reduce");
    assert_eq!(
        output.artifact.provenance.retry_reason.as_deref(),
        Some("reduce_invalid")
    );
    assert!(output.artifact.provenance.parser_recovered >= 1);
}

#[test]
fn short_single_pass_skips_decision_missed_double_generation() {
    let dir = std::env::temp_dir().join(format!(
        "mr-pipeline-short-sp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = super::super::store::summary_paths(&dir, "shortsp", "shortsp.wav".to_string());
    let utterances = vec![
        serde_json::json!({"start":0.0,"end":1.0,"speaker":"Анна","text":"Решили перенести запуск."}),
        serde_json::json!({"start":1.0,"end":2.0,"speaker":"Борис","text":"Борис подготовит отчёт до среды."}),
        serde_json::json!({"start":2.0,"end":3.0,"speaker":"Анна","text":"Что по срокам релизного цикла?"}),
    ];
    std::fs::write(
        &paths.transcript,
        serde_json::to_vec(&serde_json::json!({"utterances": utterances})).unwrap(),
    )
    .unwrap();
    let spec = JobSpec {
        paths: paths.clone(),
        preset_id: "meeting".to_string(),
        detail: Detail::Short,
        confirmed_sensitive: false,
        allow_downgrade: false,
        force: false,
        model_sha: config::model_sha256().to_string(),
    };
    let mut backend = FakeBackend::new("no_decisions");
    let cancel = CancelToken::new();
    let mut on_event = |_event: BackendEvent| {};
    let res = super::run(&spec, &mut backend, &cancel, &mut on_event).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(backend.calls(), 1);
    assert_eq!(res.artifact.provenance.parser_retries, 0);
}
