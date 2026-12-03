use mr_summarize::chunk::{self, Chunk, MAX_CHUNKS};
use mr_summarize::prompt::{CitationMode, ReduceScope};
use mr_summarize::{preset, prompt, structured, Detail, Transcript, Utterance};

use super::super::SummaryJobError;
#[cfg(test)]
use super::{generate_with_retry, Generated};
use super::{
    map_backend, request, CancelToken, GenCtx, GenerateRequest, PromptRequest, SummaryBackend,
};

pub(super) const REPAIR_RESERVE: u32 = 256;
const SINGLE_PASS_MAX_CHARS: usize = 10_000;
#[cfg(test)]
const REDUCE_GROUP_SIZE: usize = 4;

pub(super) fn map_max_events(detail: Detail, chars: usize, chunk_count: usize) -> usize {
    // Общий бюджет событий растёт от длины записи, а не фиксируется на чанк:
    // короткие встречи не голодают, а 2–3-часовые не генерируют лишнее сверх лимита reconcile.
    let target_total = match detail {
        Detail::Short => (16 + chars / 10_000).min(28),
        Detail::Normal => (28 + chars / 4_000).min(56),
        Detail::Long => (40 + chars / 2_500).min(80),
    };
    let min_per_chunk = match detail {
        Detail::Short => 4,
        Detail::Normal => 5,
        Detail::Long => 5,
    };
    target_total
        .div_ceil(chunk_count.max(1))
        .clamp(min_per_chunk, 12)
}

pub(super) fn map_max_tokens(max_events: usize) -> u32 {
    // Потолок с запасом на компактный JSON: при раннем EOS лишний запас стоит 0 мс,
    // а обрыв по max_tokens вызывает повторный прогон чанка.
    ((max_events as u32) * 110 + 192).clamp(768, 1536)
}

pub(super) fn synthesis_a_max_tokens(detail: Detail, chars: usize) -> u32 {
    match detail {
        Detail::Short => 768,
        Detail::Normal if chars >= 45_000 => 1792,
        Detail::Normal => 1536,
        Detail::Long => 2048,
    }
}

pub(super) fn synthesis_b_max_tokens(detail: Detail, chars: usize) -> u32 {
    match detail {
        Detail::Short => 768,
        Detail::Normal if chars >= 45_000 => 2304,
        Detail::Normal => 2048,
        Detail::Long => 3072,
    }
}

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
    // Длинные встречи свыше порога 10K символов (и рискованные для iGPU большие
    // окна) всегда идут в чанковую карту вместо длинного одиночного прогона.
    let single_char_ceiling =
        SINGLE_PASS_MAX_CHARS.min((ctx.info.n_ctx as usize).saturating_mul(2));
    if chars <= single_char_ceiling {
        if let Some(prompt) = single_pass(backend, preset, transcript, ctx)? {
            return Ok(Plan::Single(prompt));
        }
    }
    Ok(Plan::Map(map_plan(backend, preset, transcript, ctx)?))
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
    pub(super) chunks: Vec<Chunk>,
    pub(super) coverage: f64,
}

fn map_plan(
    backend: &mut dyn SummaryBackend,
    preset: &preset::Preset,
    transcript: &Transcript,
    ctx: &GenCtx<'_>,
) -> Result<MapPlan, SummaryJobError> {
    let nonce = structured::map_nonce(transcript);
    let mut pending =
        chunk::plan_for_context(transcript, MAX_CHUNKS, ctx.info.n_ctx as usize).chunks;
    let max_events = map_max_events(ctx.detail, transcript.total_chars(), pending.len());
    let map_tokens = map_max_tokens(max_events);
    pending.reverse();
    let mut requests = Vec::new();
    let mut chunks = Vec::new();
    let mut covered_end = 0;
    let mut partial_chars = 0;
    while let Some(mut chunk) = pending.pop() {
        let utterances = &transcript.utterances[chunk.start..chunk.end];
        if utterances.iter().all(|turn| turn.text.trim().is_empty()) {
            covered_end = chunk.end;
            continue;
        }
        let min_events = structured::recommended_min_events(&transcript.utterances, chunk);
        let grammar = structured::json_map_grammar(preset, min_events, max_events);
        let mut candidate = request(
            ctx.info,
            structured::build_json_map(
                preset,
                transcript,
                chunk,
                ctx.language,
                min_events,
                max_events,
                &nonce,
            ),
            map_tokens,
            Some(grammar),
        );
        candidate.req.temperature = 0.15;
        if fits(backend, &candidate.req, ctx.cancel, REPAIR_RESERVE)? {
            requests.push(candidate);
            chunks.push(chunk);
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
                transcript,
                chunk.start,
                turn,
                ctx,
                map_tokens,
                max_events,
                &nonce,
                &mut requests,
            )?;
            for _ in before..requests.len() {
                chunks.push(Chunk {
                    start: chunk.start,
                    end: chunk.start + 1,
                });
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
        chunks,
        coverage: covered_chars as f64 / transcript.total_chars() as f64,
    })
}

#[allow(clippy::too_many_arguments)]
fn split_turn(
    backend: &mut dyn SummaryBackend,
    preset: &preset::Preset,
    transcript: &Transcript,
    index: usize,
    turn: &Utterance,
    ctx: &GenCtx<'_>,
    map_tokens: u32,
    max_events: usize,
    nonce: &str,
    requests: &mut Vec<PromptRequest>,
) -> Result<usize, SummaryJobError> {
    let text = turn.text.trim();
    let mid = split_point(text).ok_or(SummaryJobError::InvalidOutput)?;
    let grammar = structured::json_map_grammar(preset, 0, max_events);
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
        let mut candidate = request(
            ctx.info,
            structured::build_json_map_slice(
                preset,
                &transcript.utterances,
                &[slice],
                index,
                ctx.language,
                0,
                max_events,
                nonce,
            ),
            map_tokens,
            Some(grammar.clone()),
        );
        candidate.req.temperature = 0.15;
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

#[cfg(test)]
#[allow(dead_code)]
pub(super) enum Reduction {
    Generated(Generated),
    Merge(Option<PromptRequest>),
}

#[cfg(test)]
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

#[cfg(test)]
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

#[cfg(test)]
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
    fn large_reduce_uses_two_levels() {
        let mut backend = FakeBackend::new("reduce_compact");
        let info = backend.probe().unwrap();
        let mut ctx = GenCtx {
            info: &info,
            detail: Detail::Long,
            max_tokens: mr_summarize::Detail::Long.max_tokens(),
            cancel: &CancelToken::new(),
            on_event: &mut |_| {},
            retry: &mut Default::default(),
            language: Language::Ru,
        };
        let partial_len = (info.n_ctx as usize / 4).max(4_000);
        let partials = vec!["я".repeat(partial_len); 9];
        let preset = preset::require("meeting").unwrap();
        let mut levels = 0;
        let result = reduce(&mut backend, preset, &partials, &mut ctx, &mut levels).unwrap();
        assert!(matches!(result, Reduction::Generated(_)));
        assert_eq!(levels, 2);
        assert_eq!(backend.calls(), 3);
    }

    #[test]
    fn map_event_and_token_budgets_scale_with_recording_length() {
        // Короткая 2-чанковая встреча получает высокий потолок на чанк, а 3-часовая укладывается в reconcile.
        let short_ev = map_max_events(Detail::Normal, 14_000, 2);
        let hour_ev = map_max_events(Detail::Long, 57_000, 6);
        let long_ev = map_max_events(Detail::Long, 150_000, 16);
        assert_eq!(short_ev, 12);
        assert!((9..=12).contains(&hour_ev), "hour_ev={hour_ev}");
        assert_eq!(long_ev, 5);
        assert!(long_ev * 16 <= mr_summarize::structured::reconcile::MAX_RECONCILED_EVENTS);
        assert!(map_max_tokens(hour_ev) >= 1024);
        assert_eq!(synthesis_a_max_tokens(Detail::Long, 57_000), 2048);
        assert_eq!(synthesis_b_max_tokens(Detail::Long, 57_000), 3072);
    }
}
