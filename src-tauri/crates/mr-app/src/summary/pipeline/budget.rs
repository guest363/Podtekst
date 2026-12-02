use mr_summarize::chunk::{self, Chunk, MAX_CHUNKS};
use mr_summarize::prompt::{CitationMode, ReduceScope};
use mr_summarize::{preset, prompt, Transcript, Utterance};

use super::super::SummaryJobError;
use super::{
    generate_with_retry, map_backend, request, CancelToken, GenCtx, GenerateRequest, Generated,
    PromptRequest, SummaryBackend,
};

pub(super) const REPAIR_RESERVE: u32 = 256;
const REDUCE_GROUP_SIZE: usize = 4;

pub(super) fn fits(
    backend: &mut dyn SummaryBackend,
    req: &GenerateRequest,
    cancel: &CancelToken,
    reserve: u32,
) -> Result<bool, SummaryJobError> {
    let input_tokens = backend
        .count_input_tokens(req, cancel)
        .map_err(map_backend)?;
    Ok(
        u64::from(input_tokens) + u64::from(req.max_tokens) + u64::from(reserve)
            <= u64::from(req.n_ctx),
    )
}

pub(super) enum Plan {
    Single(PromptRequest),
    Map(MapPlan),
}

pub(super) fn plan(
    backend: &mut dyn SummaryBackend,
    preset: &preset::Preset,
    transcript: &Transcript,
    chars: usize,
    ctx: &GenCtx<'_>,
) -> Result<Plan, SummaryJobError> {
    // Порог одного прохода совпадает с `chunk::MAX_CHARS` (P1): выше него 4B-модель
    // теряет середину встречи даже внутри 16k контекста.
    if chars > super::config::MAX_CHARS || chars > chunk::MAX_CHARS {
        return Ok(Plan::Map(map_plan(backend, preset, transcript, ctx)?));
    }
    match single_pass(backend, preset, transcript, ctx)? {
        Some(prompt) => Ok(Plan::Single(prompt)),
        None => Ok(Plan::Map(map_plan(backend, preset, transcript, ctx)?)),
    }
}

fn single_pass(
    backend: &mut dyn SummaryBackend,
    preset: &preset::Preset,
    transcript: &Transcript,
    ctx: &GenCtx<'_>,
) -> Result<Option<PromptRequest>, SummaryJobError> {
    let grammar = prompt::markdown_grammar(
        preset,
        ctx.language,
        ReduceScope::AllSections,
        CitationMode::Required,
    );
    let candidate = request(
        ctx.info,
        prompt::build(preset, &transcript.utterances, ctx.language),
        ctx.max_tokens,
        Some(grammar),
    );
    Ok(fits(backend, &candidate.req, ctx.cancel, REPAIR_RESERVE)?.then_some(candidate))
}

pub(super) struct MapPlan {
    pub(super) requests: Vec<PromptRequest>,
    pub(super) time_spans: Vec<(f64, f64)>,
    pub(super) coverage: f64,
}

fn map_plan(
    backend: &mut dyn SummaryBackend,
    preset: &preset::Preset,
    transcript: &Transcript,
    ctx: &GenCtx<'_>,
) -> Result<MapPlan, SummaryJobError> {
    let grammar = prompt::markdown_grammar(
        preset,
        ctx.language,
        ReduceScope::AllSections,
        CitationMode::Required,
    );
    let mut pending = chunk::plan(transcript, MAX_CHUNKS).chunks;
    pending.reverse();
    let mut requests = Vec::new();
    let mut time_spans = Vec::new();
    let mut covered_end = 0;
    let mut partial_chars = 0;
    while let Some(mut chunk) = pending.pop() {
        let utterances = &transcript.utterances[chunk.start..chunk.end];
        if utterances.iter().all(|turn| turn.text.trim().is_empty()) {
            covered_end = chunk.end;
            continue;
        }
        let candidate = request(
            ctx.info,
            prompt::build_map(preset, utterances, ctx.language, chunk.start),
            ctx.max_tokens,
            Some(grammar.clone()),
        );
        if fits(backend, &candidate.req, ctx.cancel, REPAIR_RESERVE)? {
            let span = (
                utterances.first().map(|u| u.start).unwrap_or(0.0),
                utterances.last().map(|u| u.end).unwrap_or(0.0),
            );
            requests.push(candidate);
            time_spans.push(span);
            covered_end = chunk.end;
        } else if chunk.start < covered_end {
            chunk.start = covered_end;
            pending.push(chunk);
        } else if chunk.end - chunk.start > 1 {
            let mid = chunk.start + (chunk.end - chunk.start) / 2;
            pending.push(Chunk {
                start: mid,
                end: chunk.end,
            });
            pending.push(Chunk {
                start: chunk.start,
                end: mid,
            });
        } else {
            let turn = &utterances[0];
            let before = requests.len();
            let consumed = split_turn(
                backend,
                preset,
                chunk.start,
                turn,
                ctx,
                &grammar,
                &mut requests,
            )?;
            for _ in before..requests.len() {
                time_spans.push((turn.start, turn.end));
            }
            let text = turn.text.trim();
            if consumed < text.len() {
                partial_chars = text[..consumed].chars().count();
                break;
            }
            covered_end = chunk.end;
        }
        if requests.len() == MAX_CHUNKS {
            break;
        }
    }
    if requests.is_empty() {
        return Err(SummaryJobError::InvalidOutput);
    }
    let covered_chars = transcript.utterances[..covered_end]
        .iter()
        .map(|turn| turn.text.trim().chars().count())
        .sum::<usize>()
        + partial_chars;
    Ok(MapPlan {
        requests,
        time_spans,
        coverage: covered_chars as f64 / transcript.total_chars() as f64,
    })
}

fn split_turn(
    backend: &mut dyn SummaryBackend,
    preset: &preset::Preset,
    index: usize,
    turn: &Utterance,
    ctx: &GenCtx<'_>,
    grammar: &str,
    requests: &mut Vec<PromptRequest>,
) -> Result<usize, SummaryJobError> {
    let text = turn.text.trim();
    let mid = split_point(text).ok_or(SummaryJobError::InvalidOutput)?;
    let mut pending = vec![mid..text.len(), 0..mid];
    let mut consumed = 0;
    while let Some(range) = pending.pop() {
        let part = &text[range.clone()];
        if part.trim().is_empty() {
            consumed = range.end;
            continue;
        }
        let slice = Utterance {
            start: turn.start,
            end: turn.end,
            speaker: turn.speaker.clone(),
            text: part.to_string(),
        };
        let candidate = request(
            ctx.info,
            prompt::build_map(preset, &[slice], ctx.language, index),
            ctx.max_tokens,
            Some(grammar.to_owned()),
        );
        if fits(backend, &candidate.req, ctx.cancel, REPAIR_RESERVE)? {
            requests.push(candidate);
            consumed = range.end;
            if requests.len() == MAX_CHUNKS {
                break;
            }
        } else {
            let mid = range.start + split_point(part).ok_or(SummaryJobError::InvalidOutput)?;
            pending.push(mid..range.end);
            pending.push(range.start..mid);
        }
    }
    Ok(consumed)
}

fn split_point(text: &str) -> Option<usize> {
    let center = text.len() / 2;
    let mid = match text.floor_char_boundary(center) {
        0 => text.ceil_char_boundary(center),
        boundary => boundary,
    };
    if mid == 0 || mid == text.len() {
        return None;
    }
    Some(
        text[..mid]
            .rfind(char::is_whitespace)
            .filter(|&index| index >= mid.div_ceil(2))
            .unwrap_or(mid),
    )
}

pub(super) enum Reduction {
    Generated(Generated),
    Merge(Option<PromptRequest>),
}

pub(super) fn reduce(
    backend: &mut dyn SummaryBackend,
    preset: &preset::Preset,
    partials: &[String],
    ctx: &mut GenCtx<'_>,
    levels: &mut usize,
) -> Result<Reduction, SummaryJobError> {
    let candidate = reduce_request(preset, partials, ctx);
    if fits(backend, &candidate.req, ctx.cancel, REPAIR_RESERVE)? {
        *levels = 1;
        return finish_reduce(backend, preset, candidate, ctx);
    }

    let mut next_level = Vec::new();
    let group_size = REDUCE_GROUP_SIZE.min(partials.len().div_ceil(2));
    let mut groups = partials.chunks(group_size).rev().collect::<Vec<_>>();
    while let Some(group) = groups.pop() {
        if group.len() == 1 {
            next_level.push(group[0].clone());
            continue;
        }
        let candidate = reduce_request(preset, group, ctx);
        if !fits(backend, &candidate.req, ctx.cancel, REPAIR_RESERVE)? {
            let (first, second) = group.split_at(group.len() / 2);
            groups.push(second);
            groups.push(first);
            continue;
        }
        match generate_with_retry(backend, candidate, preset, ctx) {
            Ok(generated) => next_level.push(generated.raw),
            Err(SummaryJobError::InvalidOutput) => return Ok(Reduction::Merge(None)),
            Err(error) => return Err(error),
        }
    }
    if next_level.len() == partials.len() {
        return Ok(Reduction::Merge(None));
    }
    *levels = 1;
    let candidate = reduce_request(preset, &next_level, ctx);
    if !fits(backend, &candidate.req, ctx.cancel, REPAIR_RESERVE)? {
        return Ok(Reduction::Merge(None));
    }
    *levels = 2;
    finish_reduce(backend, preset, candidate, ctx)
}

fn reduce_request(preset: &preset::Preset, partials: &[String], ctx: &GenCtx<'_>) -> PromptRequest {
    let grammar = prompt::markdown_grammar(
        preset,
        ctx.language,
        ReduceScope::NarrativeOnly,
        CitationMode::Optional,
    );
    let max_tokens = if partials.len() >= 4 {
        ctx.max_tokens.max(1536)
    } else {
        ctx.max_tokens
    };
    request(
        ctx.info,
        prompt::build_reduce_scoped(preset, ctx.language, partials, ReduceScope::NarrativeOnly),
        max_tokens,
        Some(grammar),
    )
}

fn finish_reduce(
    backend: &mut dyn SummaryBackend,
    preset: &preset::Preset,
    candidate: PromptRequest,
    ctx: &mut GenCtx<'_>,
) -> Result<Reduction, SummaryJobError> {
    match generate_with_retry(backend, candidate.clone(), preset, ctx) {
        Ok(generated) => Ok(Reduction::Generated(generated)),
        Err(SummaryJobError::InvalidOutput) => Ok(Reduction::Merge(Some(candidate))),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use crate::summary::fake::FakeBackend;
    use mr_summarize::text::Language;

    use super::*;

    #[test]
    fn single_pass_counts_speaker_labels_and_reserves_output() {
        let mut backend = FakeBackend::new("ok");
        let info = backend.probe().unwrap();
        let ctx = GenCtx {
            info: &info,
            max_tokens: mr_summarize::Detail::Long.max_tokens(),
            cancel: &CancelToken::new(),
            on_event: &mut |_| {},
            retry: &mut Default::default(),
            language: Language::Ru,
        };
        let mut transcript = Transcript {
            utterances: vec![Utterance {
                speaker: "S".to_string(),
                text: "я".repeat(18_000),
                ..Default::default()
            }],
        };
        let preset = preset::require("meeting").unwrap();
        assert!(single_pass(&mut backend, preset, &transcript, &ctx)
            .unwrap()
            .is_some());

        transcript.utterances[0].speaker = "S".repeat(24_000);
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
            max_tokens: mr_summarize::Detail::Long.max_tokens(),
            cancel: &CancelToken::new(),
            on_event: &mut |_| {},
            retry: &mut Default::default(),
            language: Language::Other,
        };
        let speaker = "S".repeat(26_000);
        let source = Transcript {
            utterances: vec![Utterance {
                speaker: speaker.clone(),
                text: "👋".repeat(7_000),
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
    fn large_reduce_uses_two_levels() {
        let mut backend = FakeBackend::new("reduce_compact");
        let info = backend.probe().unwrap();
        let mut ctx = GenCtx {
            info: &info,
            max_tokens: mr_summarize::Detail::Long.max_tokens(),
            cancel: &CancelToken::new(),
            on_event: &mut |_| {},
            retry: &mut Default::default(),
            language: Language::Ru,
        };
        let partials = vec!["я".repeat(4_000); 9];
        let preset = preset::require("meeting").unwrap();
        let mut levels = 0;
        let result = reduce(&mut backend, preset, &partials, &mut ctx, &mut levels).unwrap();
        assert!(matches!(result, Reduction::Generated(_)));
        assert_eq!(levels, 2);
        assert_eq!(backend.calls(), 3);
    }
}
