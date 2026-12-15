use mr_summarize::chunk::{self, Chunk, MAX_CHUNKS};
use mr_summarize::{preset, structured, Detail, Transcript, Utterance};

use super::super::SummaryJobError;
use super::{
    map_backend, request, CancelToken, GenCtx, GenerateRequest, PromptRequest, SummaryBackend,
};

pub(super) const REPAIR_RESERVE: u32 = 256;
const QUALITY_SINGLE_PASS_MAX_CHARS: usize = 120_000;

fn single_pass_max_chars(n_ctx: u32, detail: Detail) -> usize {
    if n_ctx >= crate::summary::config::CONTEXT_QUALITY_TOKENS {
        return QUALITY_SINGLE_PASS_MAX_CHARS;
    }
    // 30K-симв. потолок проверен корпусом для Normal/Long: задачи проседали (-5 из 31),
    // поэтому для них держим 14K (map-reduce). Short ограничен 5 тезисами и помещается в 24K.
    let cap = match detail {
        Detail::Short => 24_000,
        Detail::Normal | Detail::Long => 14_000,
    };
    cap.min((n_ctx as usize).saturating_mul(2))
}

pub(super) fn map_max_events(detail: Detail, chars: usize, chunk_count: usize) -> usize {
    // Общий бюджет событий растёт от длины записи, а не фиксируется на чанк:
    // короткие встречи не голодают, а 2–3-часовые не генерируют лишнее сверх лимита reconcile.
    let target_total = match detail {
        Detail::Short => (16 + chars / 10_000).min(28),
        Detail::Normal => (24 + chars / 4_500).min(48),
        Detail::Long => (40 + chars / 2_500).min(80),
    };
    let (min_per_chunk, max_per_chunk) = match detail {
        Detail::Short => (4, 8),
        Detail::Normal => (5, 9),
        Detail::Long => (5, 18),
    };
    target_total
        .div_ceil(chunk_count.max(1))
        .clamp(min_per_chunk, max_per_chunk)
}

pub(super) fn map_max_tokens(max_events: usize) -> u32 {
    // Потолок с запасом на компактный JSON: при раннем EOS лишний запас стоит 0 мс,
    // а обрыв по max_tokens вызывает повторный прогон чанка.
    ((max_events as u32) * 110 + 192).clamp(768, 2304)
}

pub(super) fn synthesis_max_tokens(detail: Detail, chars: usize, n_ctx: u32) -> u32 {
    // Полный проход длинной записи несёт все секции в одном выводе: 3584 обрезал
    // задачи на 29K-симв. записях; недоиспользованный запас стоит ноль (ранний EOS).
    // Половина контекста - защита слабых машин: вывод не съедает место промпта.
    let long = 8000.min(n_ctx / 2);
    match detail {
        Detail::Short => 1280.min(n_ctx / 2),
        Detail::Normal if chars >= 45_000 => 2816.min(n_ctx / 2),
        Detail::Normal => 2304.min(n_ctx / 2),
        Detail::Long => long,
    }
}

pub(super) fn fits(
    backend: &mut dyn SummaryBackend,
    req: &GenerateRequest,
    cancel: &CancelToken,
    reserve: u32,
) -> Result<bool, SummaryJobError> {
    let effective_ctx = backend.effective_n_ctx(req.n_ctx);
    // В байтовом BPE 1 токен >= 1 байта UTF-8; с запасом 64 токена на шаблон чата
    // короткие запросы (включая все батчи сверки) не требуют HTTP-раундтрипа `/input_tokens`.
    let upper_tokens = (req.system.len() + req.prompt.len()) as u64
        + 64
        + u64::from(req.max_tokens)
        + u64::from(reserve);
    if effective_ctx >= 4_096 && upper_tokens <= u64::from(effective_ctx) {
        cancel.check().map_err(map_backend)?;
        return Ok(true);
    }
    let input_tokens = backend
        .count_input_tokens(req, cancel)
        .map_err(map_backend)?;
    let effective_ctx = backend.effective_n_ctx(req.n_ctx);
    Ok(
        u64::from(input_tokens) + u64::from(req.max_tokens) + u64::from(reserve)
            <= u64::from(effective_ctx),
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
    let single_char_ceiling = single_pass_max_chars(ctx.info.n_ctx, ctx.detail);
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
    let Some(prompt) =
        structured::build_single_pass(preset, &transcript.utterances, ctx.language, ctx.detail)
    else {
        return Ok(None);
    };
    let grammar = structured::single_pass_grammar(preset, ctx.detail, transcript.total_chars());
    let max_tokens = if ctx.info.n_ctx >= crate::summary::config::CONTEXT_QUALITY_TOKENS {
        match ctx.detail {
            Detail::Short => 1280,
            Detail::Normal => 2816,
            Detail::Long => 8000,
        }
    } else {
        match ctx.detail {
            Detail::Short => 1024,
            Detail::Normal => ctx.max_tokens.min(1792),
            Detail::Long => ctx.max_tokens.max(2048),
        }
    };
    let mut candidate = request(ctx.info, prompt, max_tokens, grammar);
    candidate.req.temperature = 0.15;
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
    // Контекстные лимиты склеивают встречу чуть длиннее одиночного прохода в один чанк, а лимит
    // событий на вызов тот же: конец встречи выпадает целиком. Базовые лимиты дают два чанка.
    if pending.len() == 1 {
        pending = chunk::plan_compact(transcript, MAX_CHUNKS).chunks;
    }
    let max_events = map_max_events(ctx.detail, transcript.total_chars(), pending.len());
    let map_tokens = map_max_tokens(max_events);
    let map_grammar = structured::json_map_grammar(preset, max_events);
    pending.reverse();
    let mut requests = Vec::new();
    let mut chunks = Vec::new();
    let mut covered_end = 0;
    let mut partial_chars = 0;
    while let Some(chunk) = pending.pop() {
        let utterances = &transcript.utterances[chunk.start..chunk.end];
        if utterances.iter().all(|turn| turn.text.trim().is_empty()) {
            covered_end = chunk.end;
            continue;
        }
        let mut candidate = request(
            ctx.info,
            structured::build_json_map(preset, transcript, chunk, ctx.language, max_events, &nonce),
            map_tokens,
            Some(map_grammar.clone()),
        );
        candidate.req.temperature = 0.15;
        if fits(backend, &candidate.req, ctx.cancel, REPAIR_RESERVE)? {
            requests.push(candidate);
            chunks.push(chunk);
            covered_end = chunk.end;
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
    let grammar = structured::json_map_grammar(preset, max_events);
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
#[path = "budget_tests.rs"]
mod tests;
