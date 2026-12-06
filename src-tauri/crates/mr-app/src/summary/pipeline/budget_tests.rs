use crate::summary::fake::FakeBackend;
use mr_summarize::text::Language;

use super::*;

#[test]
fn single_pass_counts_speaker_labels_and_reserves_output() {
    let mut backend = FakeBackend::new("ok");
    let info = backend.probe().unwrap();
    let ctx = GenCtx {
        info: &info,
        detail: Detail::Long,
        max_tokens: mr_summarize::Detail::Long.max_tokens(),
        cancel: &CancelToken::new(),
        on_event: &mut |_| {},
        retry: &mut Default::default(),
        language: Language::Ru,
    };
    let mut transcript = Transcript {
        utterances: vec![Utterance {
            speaker: "S".to_string(),
            text: "я".repeat((info.n_ctx as usize / 2).min(9_000)),
            ..Default::default()
        }],
    };
    let preset = preset::require("meeting").unwrap();
    assert!(single_pass(&mut backend, preset, &transcript, &ctx)
        .unwrap()
        .is_some());

    transcript.utterances[0].speaker = "S".repeat(info.n_ctx as usize * 2 + 4_000);
    assert!(single_pass(&mut backend, preset, &transcript, &ctx)
        .unwrap()
        .is_none());
}

#[test]
fn long_turn_splits_without_losing_utf8_or_speaker() {
    let mut backend = FakeBackend::new("ok");
    let info = backend.probe().unwrap();
    let ctx = GenCtx {
        info: &info,
        detail: Detail::Long,
        max_tokens: mr_summarize::Detail::Long.max_tokens(),
        cancel: &CancelToken::new(),
        on_event: &mut |_| {},
        retry: &mut Default::default(),
        language: Language::Other,
    };
    let speaker = "S".repeat(info.n_ctx as usize + 4_000);
    let source = Transcript {
        utterances: vec![Utterance {
            speaker: speaker.clone(),
            text: "👋".repeat(info.n_ctx as usize + 4_000),
            ..Default::default()
        }],
    };
    let preset = preset::require("meeting").unwrap();
    let plan = map_plan(&mut backend, preset, &source, &ctx).unwrap();
    assert!(plan.requests.len() > 1);
    assert!(plan
        .requests
        .iter()
        .all(|prompt| prompt.req.prompt.contains(&speaker)));
    let covered: usize = plan
        .requests
        .iter()
        .map(|prompt| prompt.req.prompt.matches('👋').count())
        .sum();
    assert_eq!(covered, source.total_chars());
    assert_eq!(plan.coverage, 1.0);
}

#[test]
fn meeting_just_over_single_pass_is_not_one_chunk() {
    let mut backend = FakeBackend::new("ok");
    let info = backend.probe().unwrap();
    let ctx = GenCtx {
        info: &info,
        detail: Detail::Long,
        max_tokens: mr_summarize::Detail::Long.max_tokens(),
        cancel: &CancelToken::new(),
        on_event: &mut |_| {},
        retry: &mut Default::default(),
        language: Language::Ru,
    };
    let lines = single_pass_max_chars(info.n_ctx) / 70 + 5;
    let transcript = Transcript {
        utterances: (0..lines)
            .map(|i| Utterance {
                speaker: "S".to_string(),
                text: format!("Пункт {i}: обсудили и решили подготовить отчёт к среде, сроки записали в протокол."),
                ..Default::default()
            })
            .collect(),
    };
    assert!(transcript.total_chars() > single_pass_max_chars(info.n_ctx));
    let plan = map_plan(
        &mut backend,
        preset::require("meeting").unwrap(),
        &transcript,
        &ctx,
    )
    .unwrap();
    assert!(plan.requests.len() >= 2, "chunks={}", plan.requests.len());
    assert_eq!(plan.coverage, 1.0);
}

#[test]
fn map_event_and_token_budgets_scale_with_recording_length() {
    // Короткая 2-чанковая встреча получает высокий потолок на чанк, а 3-часовая укладывается в reconcile.
    let short_ev = map_max_events(Detail::Normal, 14_000, 2);
    let hour_ev = map_max_events(Detail::Long, 57_000, 6);
    let long_ev = map_max_events(Detail::Long, 150_000, 16);
    assert_eq!(short_ev, 9);
    assert!((9..=12).contains(&hour_ev), "hour_ev={hour_ev}");
    assert_eq!(long_ev, 5);
    assert!(long_ev * 16 <= mr_summarize::structured::reconcile::MAX_RECONCILED_EVENTS);
    // Двухчастная получасовая встреча не голодает из-за потолка на чанк: 12 событий теряли предмет и требования.
    let two_chunk_ev = map_max_events(Detail::Long, 29_000, 2);
    assert_eq!(two_chunk_ev, 18);
    assert!(map_max_tokens(two_chunk_ev) >= (two_chunk_ev * 110 + 192) as u32);
    assert!(map_max_tokens(hour_ev) >= 1024);
    // Половина контекста ограничивает вывод на слабых машинах (CPU fallback 8K).
    assert_eq!(synthesis_max_tokens(Detail::Long, 57_000, 24_576), 8000);
    assert_eq!(synthesis_max_tokens(Detail::Long, 57_000, 8_192), 4096);
    assert_eq!(synthesis_max_tokens(Detail::Normal, 30_000, 24_576), 2304);
}

#[test]
fn single_pass_ceiling_scales_with_context() {
    assert_eq!(single_pass_max_chars(4_096), 8_192);
    assert_eq!(single_pass_max_chars(16_384), 14_000);
    assert_eq!(single_pass_max_chars(32_768), 14_000);
}
