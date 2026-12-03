use mr_summarize::artifact::Warning;
use mr_summarize::parse::ParsedSummary;
use mr_summarize::{preset, structured, text, Detail, Transcript};

use super::super::SummaryJobError;
use super::budget::{self, MapPlan};
use super::{map_backend, request, request_seed, screen_output, GenCtx, PromptRequest};
use super::{BackendEvent, Phase, SummaryBackend};

/// Выполняет структурированный конвейер Stage 1 JSON-карты, Stage 2 очистки
/// и раздельного синтеза (часть А — решения/задачи, часть Б — обзор и статусы).
pub(super) fn run_structured_map(
    backend: &mut dyn SummaryBackend,
    preset: &preset::Preset,
    transcript: &Transcript,
    plan: MapPlan,
    output_language: text::Language,
    ctx: &mut GenCtx<'_>,
    warnings: &mut Vec<Warning>,
) -> Result<ParsedSummary, SummaryJobError> {
    let chunk_count = plan.requests.len();
    let total_turns = transcript.utterances.len();
    let mut all_topics = Vec::new();
    let mut all_events = Vec::new();
    let mut empty_chunks = 0usize;
    let mut parser_recovered = 0usize;
    let mut map_injection = 0usize;

    for (index, (prompt_req, chunk)) in plan.requests.into_iter().zip(plan.chunks).enumerate() {
        ctx.cancel.check().map_err(map_backend)?;
        (ctx.on_event)(BackendEvent {
            phase: Phase::Map,
            tokens_done: index as u32,
            tokens_total: chunk_count as u32,
        });
        let chunk_out = run_map_chunk(backend, &prompt_req, chunk, index, total_turns, ctx)?;
        map_injection += chunk_out.injected;
        parser_recovered += chunk_out.recovered;
        if chunk_out.events.is_empty() {
            empty_chunks += 1;
        }
        all_topics.extend(chunk_out.topics);
        all_events.extend(chunk_out.events);
    }

    if empty_chunks * 10 > chunk_count * 3 {
        warnings.push(Warning::CoverageLow);
    }
    if all_events.is_empty() {
        return Err(SummaryJobError::InvalidOutput);
    }

    let reconciled = structured::reconcile_map_events(all_topics, all_events, transcript, preset);
    if reconciled.events.is_empty() {
        return Err(SummaryJobError::InvalidOutput);
    }

    (ctx.on_event)(BackendEvent {
        phase: Phase::Reduce,
        tokens_done: 0,
        tokens_total: 0,
    });

    let chars = transcript.total_chars();
    let mut synth_injected = 0usize;
    let raw_a = if let (Some(prompt_a), Some(grammar_a)) = (
        structured::build_synthesis_call_a(
            preset,
            &reconciled,
            &transcript.utterances,
            output_language,
        ),
        structured::synthesis_call_a_grammar(preset),
    ) {
        let mut req = request(
            ctx.info,
            prompt_a,
            budget::synthesis_a_max_tokens(ctx.detail, chars),
            Some(grammar_a),
        );
        req.req.temperature = 0.15;
        let (raw, inj) = generate_json_call(backend, req, ctx)?;
        synth_injected += inj;
        raw
    } else {
        None
    };

    let max_per_sec = match ctx.detail {
        Detail::Short => 4,
        Detail::Normal => 6,
        Detail::Long => 9,
    };
    let raw_b = if let (Some(prompt_b), Some(grammar_b)) = (
        structured::build_synthesis_call_b(
            preset,
            &reconciled,
            &transcript.utterances,
            output_language,
            ctx.detail,
        ),
        structured::synthesis_call_b_grammar(preset, max_per_sec),
    ) {
        let mut req = request(
            ctx.info,
            prompt_b,
            budget::synthesis_b_max_tokens(ctx.detail, chars),
            Some(grammar_b),
        );
        req.req.temperature = 0.15;
        let (raw, inj) = generate_json_call(backend, req, ctx)?;
        synth_injected += inj;
        raw
    } else {
        None
    };

    let total_inj = map_injection + synth_injected;
    if total_inj > 0 && !warnings.contains(&Warning::InjectionSuspected) {
        warnings.push(Warning::InjectionSuspected);
    }

    match structured::merge_synthesis_outputs(
        preset,
        output_language,
        &reconciled,
        raw_a.as_deref(),
        raw_b.as_deref(),
    ) {
        Ok(mut parsed) => {
            parsed.parser_recovered += parser_recovered;
            parsed.injection_flagged += total_inj;
            if parsed.parser_recovered > 0 && !warnings.contains(&Warning::ParserRecovered) {
                warnings.push(Warning::ParserRecovered);
            }
            if parsed.injection_flagged > 0 && !warnings.contains(&Warning::InjectionSuspected) {
                warnings.push(Warning::InjectionSuspected);
            }
            Ok(parsed)
        }
        Err(_) => {
            // При сбое итогового синтеза не роняем задачу: переводим проверенные
            // события второго этапа напрямую в секции шаблона.
            let mut fallback =
                structured::fallback_parsed_from_events(preset, output_language, &reconciled);
            fallback.parser_recovered += parser_recovered + 1;
            fallback.injection_flagged += total_inj;
            warnings.push(Warning::ParserRecovered);
            ctx.retry.reason = Some("reduce_invalid".to_string());
            Ok(fallback)
        }
    }
}

struct ChunkOutcome {
    topics: Vec<String>,
    events: Vec<structured::MapEvent>,
    injected: usize,
    recovered: usize,
}

fn run_map_chunk(
    backend: &mut dyn SummaryBackend,
    prompt_req: &PromptRequest,
    chunk: mr_summarize::chunk::Chunk,
    index: usize,
    total_turns: usize,
    ctx: &mut GenCtx<'_>,
) -> Result<ChunkOutcome, SummaryJobError> {
    let raw = backend
        .generate(&prompt_req.req, ctx.cancel, ctx.on_event)
        .map_err(map_backend)?;
    let (clean, leaked) = screen_output(raw, &prompt_req.nonce);
    let mut total_inj = usize::from(leaked);
    if let Ok(res) =
        structured::parse_map_response_salvaged(&clean, index, chunk.start, chunk.end, total_turns)
    {
        return Ok(ChunkOutcome {
            topics: res.topics,
            events: res.events,
            injected: total_inj + res.injection_flagged,
            recovered: 0,
        });
    }

    // Повтор при пустом или битом JSON чанка с другим зерном даёт устойчивость без срыва всей встречи.
    let retry_req = request_seed(&prompt_req.req, 43);
    if budget::fits(backend, &retry_req, ctx.cancel, 0).unwrap_or(false) {
        ctx.retry.retries += 1;
        let raw2 = backend
            .generate(&retry_req, ctx.cancel, ctx.on_event)
            .map_err(map_backend)?;
        let (clean2, leaked2) = screen_output(raw2, &prompt_req.nonce);
        total_inj += usize::from(leaked2);
        if let Ok(res2) = structured::parse_map_response_salvaged(
            &clean2,
            index,
            chunk.start,
            chunk.end,
            total_turns,
        ) {
            return Ok(ChunkOutcome {
                topics: res2.topics,
                events: res2.events,
                injected: total_inj + res2.injection_flagged,
                recovered: 1,
            });
        }
    }

    Ok(ChunkOutcome {
        topics: Vec::new(),
        events: Vec::new(),
        injected: total_inj,
        recovered: 1,
    })
}

fn generate_json_call(
    backend: &mut dyn SummaryBackend,
    prompt_req: PromptRequest,
    ctx: &mut GenCtx<'_>,
) -> Result<(Option<String>, usize), SummaryJobError> {
    if !budget::fits(backend, &prompt_req.req, ctx.cancel, budget::REPAIR_RESERVE)? {
        return Ok((None, 0));
    }
    let raw = backend
        .generate(&prompt_req.req, ctx.cancel, ctx.on_event)
        .map_err(map_backend)?;
    let (clean, leaked) = screen_output(raw, &prompt_req.nonce);
    let mut injected = usize::from(leaked);
    if clean.contains('{') && clean.contains('}') {
        return Ok((Some(clean), injected));
    }

    let retry_req = request_seed(&prompt_req.req, 43);
    if budget::fits(backend, &retry_req, ctx.cancel, 0).unwrap_or(false) {
        let raw2 = backend
            .generate(&retry_req, ctx.cancel, ctx.on_event)
            .map_err(map_backend)?;
        let (clean2, leaked2) = screen_output(raw2, &prompt_req.nonce);
        injected += usize::from(leaked2);
        if clean2.contains('{') && clean2.contains('}') {
            return Ok((Some(clean2), injected));
        }
    }
    Ok((None, injected))
}
