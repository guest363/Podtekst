use mr_summarize::artifact::Warning;
use mr_summarize::parse::ParsedSummary;
use mr_summarize::{preset, structured, text, Detail, Transcript};

use super::super::SummaryJobError;
use super::budget::{self, MapPlan};
use super::{map_backend, request, request_seed, screen_output, GenCtx, PromptRequest};
use super::{BackendEvent, Phase, SummaryBackend};

/// Выполняет структурированный конвейер Stage 1 JSON-карты, Stage 2 очистки
/// и единого Stage 3 синтеза.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_structured_map(
    backend: &mut dyn SummaryBackend,
    preset: &preset::Preset,
    transcript: &Transcript,
    plan: MapPlan,
    output_language: text::Language,
    ctx: &mut GenCtx<'_>,
    warnings: &mut Vec<Warning>,
    reconcile_cache_key: Option<&str>,
) -> Result<ParsedSummary, SummaryJobError> {
    let mut parser_recovered = 0usize;
    let mut map_injection = 0usize;
    let reconciled =
        if let Some(cached) = reconcile_cache_key.and_then(super::super::cache::get_reconciled) {
            parser_recovered = cached.parser_recovered;
            map_injection = cached.injection_flagged;
            for w in cached.warnings {
                if !warnings.contains(&w) {
                    warnings.push(w);
                }
            }
            cached.plan
        } else {
            let chunk_count = plan.requests.len();
            let total_turns = transcript.utterances.len();
            let mut all_events = Vec::new();
            let mut empty_chunks = 0usize;
            let mut stage1_warnings = Vec::new();
            let slots = backend.parallel_slots().max(1);
            let items: Vec<(PromptRequest, mr_summarize::chunk::Chunk)> = plan
                .requests
                .into_iter()
                .zip(plan.chunks)
                .map(|(mut prompt_req, chunk)| {
                    // В map-reduce штраф за повтор бьёт по структурным токенам каждого следующего события:
                    // плотная часть встречи закрывалась списком из 8 событий вместо 12.
                    if chunk_count > 1 {
                        prompt_req.req.repeat_penalty = 1.0;
                    }
                    (prompt_req, chunk)
                })
                .collect();

            let mut cursor = 0usize;
            while cursor < items.len() {
                ctx.cancel.check().map_err(map_backend)?;
                (ctx.on_event)(BackendEvent {
                    phase: Phase::Map,
                    tokens_done: cursor as u32,
                    tokens_total: chunk_count as u32,
                });
                let take = map_wave_size(
                    &items[cursor..],
                    slots,
                    backend.effective_n_ctx(ctx.info.n_ctx),
                );
                if take == 1 {
                    let (prompt_req, chunk) = &items[cursor];
                    let chunk_out =
                        run_map_chunk(backend, prompt_req, *chunk, cursor, total_turns, ctx)?;
                    map_injection += chunk_out.injected;
                    parser_recovered += chunk_out.recovered;
                    if chunk_out.events.is_empty() {
                        empty_chunks += 1;
                    }
                    all_events.extend(chunk_out.events);
                } else {
                    let reqs: Vec<_> = items[cursor..cursor + take]
                        .iter()
                        .map(|(p, _)| p.req.clone())
                        .collect();
                    let raw_results = backend.generate_batch(&reqs, ctx.cancel, ctx.on_event);
                    for (offset, raw_res) in raw_results.into_iter().enumerate() {
                        let index = cursor + offset;
                        let (prompt_req, chunk) = &items[index];
                        let raw = raw_res.map_err(map_backend)?;
                        let chunk_out = finish_map_chunk(
                            backend,
                            prompt_req,
                            *chunk,
                            index,
                            total_turns,
                            raw,
                            ctx,
                        )?;
                        map_injection += chunk_out.injected;
                        parser_recovered += chunk_out.recovered;
                        if chunk_out.events.is_empty() {
                            empty_chunks += 1;
                        }
                        all_events.extend(chunk_out.events);
                    }
                }
                cursor += take;
            }

            if empty_chunks * 10 > chunk_count * 3 {
                stage1_warnings.push(Warning::CoverageLow);
                if !warnings.contains(&Warning::CoverageLow) {
                    warnings.push(Warning::CoverageLow);
                }
            }
            if all_events.is_empty() {
                return Err(SummaryJobError::InvalidOutput);
            }

            let built = structured::reconcile_map_events(all_events, transcript, preset);
            if built.events.is_empty() {
                return Err(SummaryJobError::InvalidOutput);
            }
            if let Some(key) = reconcile_cache_key {
                super::super::cache::put_reconciled(
                    key.to_owned(),
                    super::super::cache::CachedReconciled {
                        plan: built.clone(),
                        warnings: stage1_warnings,
                        parser_recovered,
                        injection_flagged: map_injection,
                    },
                );
            }
            built
        };

    (ctx.on_event)(BackendEvent {
        phase: Phase::Reduce,
        tokens_done: 0,
        tokens_total: 0,
    });

    let chars = transcript.total_chars();
    let effective_ctx = backend.effective_n_ctx(ctx.info.n_ctx);
    let mut info = ctx.info.clone();
    info.n_ctx = effective_ctx;
    let active_narr = structured::active_narrative_sections(preset, &reconciled);
    let (raw_synth, synth_injected) = if let (Some(prompt_s), Some(grammar_s)) = (
        structured::build_synthesis(
            preset,
            &reconciled,
            &transcript.utterances,
            output_language,
            ctx.detail,
        ),
        structured::synthesis_grammar_for(preset, ctx.detail, chars, &active_narr),
    ) {
        let mut req = request(
            &info,
            prompt_s,
            budget::synthesis_max_tokens(ctx.detail, chars, effective_ctx),
            Some(grammar_s),
        );
        req.req.temperature = 0.15;
        generate_json_call(
            backend,
            req,
            ctx,
            ctx.detail == Detail::Short,
            output_language,
        )?
    } else {
        (None, 0)
    };

    let total_inj = map_injection + synth_injected;
    if total_inj > 0 && !warnings.contains(&Warning::InjectionSuspected) {
        warnings.push(Warning::InjectionSuspected);
    }

    let merged = raw_synth.as_deref().map(|raw| {
        structured::merge_synthesis(
            preset,
            output_language,
            &reconciled,
            &transcript.utterances,
            raw,
        )
    });

    match merged {
        Some(Ok(mut parsed)) => {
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
        _ => {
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
    events: Vec<structured::MapEvent>,
    injected: usize,
    recovered: usize,
}

/// В режиме `--kv-unified` параллельная волна чанков должна суммарно помещаться в `n_ctx`.
fn map_wave_size(
    remaining: &[(PromptRequest, mr_summarize::chunk::Chunk)],
    slots: usize,
    n_ctx: u32,
) -> usize {
    if slots <= 1 || remaining.len() <= 1 {
        return 1;
    }
    let est = |p: &PromptRequest| -> usize {
        (p.req.system.chars().count() + p.req.prompt.chars().count()).div_ceil(2)
            + p.req.max_tokens as usize
            + 256
    };
    let cap = n_ctx as usize;
    let mut sum = est(&remaining[0].0);
    let mut take = 1;
    while take < slots && take < remaining.len() {
        let next = est(&remaining[take].0);
        if sum + next > cap {
            break;
        }
        sum += next;
        take += 1;
    }
    take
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
    finish_map_chunk(backend, prompt_req, chunk, index, total_turns, raw, ctx)
}

fn finish_map_chunk(
    backend: &mut dyn SummaryBackend,
    prompt_req: &PromptRequest,
    chunk: mr_summarize::chunk::Chunk,
    index: usize,
    total_turns: usize,
    raw: String,
    ctx: &mut GenCtx<'_>,
) -> Result<ChunkOutcome, SummaryJobError> {
    let (clean, leaked) = screen_output(raw, &prompt_req.nonce);
    let mut total_inj = usize::from(leaked);
    if let Ok(res) =
        structured::parse_map_response_salvaged(&clean, index, chunk.start, chunk.end, total_turns)
    {
        return Ok(ChunkOutcome {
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
                events: res2.events,
                injected: total_inj + res2.injection_flagged,
                recovered: 1,
            });
        }
    }

    Ok(ChunkOutcome {
        events: Vec::new(),
        injected: total_inj,
        recovered: 1,
    })
}

fn is_complete_json_object(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.starts_with('{')
        && trimmed.ends_with('}')
        && serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
}

pub(super) fn diagnostic_repair_req(
    base: &super::GenerateRequest,
    truncated: bool,
    language: text::Language,
) -> super::GenerateRequest {
    let mut req = request_seed(base, 43);
    req.temperature = 0.1;
    let hint = match (truncated, language == text::Language::En) {
        (true, true) => "\nPrevious output hit token limit. Keep items terse and omit minor details so JSON closes cleanly.",
        (true, false) => "\nПредыдущий ответ оборвался по лимиту. Формулируй пункты сжато без лишних пояснений, чтобы JSON закрылся полностью.",
        (false, true) => "\nPrevious output was invalid JSON. Return strictly valid complete JSON matching the schema.",
        (false, false) => "\nПредыдущий ответ содержал невалидный JSON. Верни строго корректный завершённый JSON по схеме.",
    };
    req.prompt.push_str(hint);
    req
}

fn generate_json_call(
    backend: &mut dyn SummaryBackend,
    prompt_req: PromptRequest,
    ctx: &mut GenCtx<'_>,
    allow_salvage_without_retry: bool,
    language: text::Language,
) -> Result<(Option<String>, usize), SummaryJobError> {
    if !budget::fits(backend, &prompt_req.req, ctx.cancel, budget::REPAIR_RESERVE)? {
        return Ok((None, 0));
    }
    let raw = backend
        .generate(&prompt_req.req, ctx.cancel, ctx.on_event)
        .map_err(map_backend)?;
    let truncated = backend.last_truncated();
    let (clean, leaked) = screen_output(raw, &prompt_req.nonce);
    let mut injected = usize::from(leaked);
    if (!truncated && is_complete_json_object(&clean))
        || (allow_salvage_without_retry && structured::has_salvageable_synthesis(&clean))
    {
        return Ok((Some(clean), injected));
    }

    let retry_req = diagnostic_repair_req(&prompt_req.req, truncated, language);
    if budget::fits(backend, &retry_req, ctx.cancel, 0).unwrap_or(false) {
        ctx.retry.retries += 1;
        let raw2 = backend
            .generate(&retry_req, ctx.cancel, ctx.on_event)
            .map_err(map_backend)?;
        let truncated2 = backend.last_truncated();
        let (clean2, leaked2) = screen_output(raw2, &prompt_req.nonce);
        injected += usize::from(leaked2);
        if !truncated2 && is_complete_json_object(&clean2) {
            return Ok((Some(clean2), injected));
        }
        let best = if clean2.len() > clean.len() {
            clean2
        } else {
            clean
        };
        if best.contains('{') {
            return Ok((Some(best), injected));
        }
    } else if clean.contains('{') {
        return Ok((Some(clean), injected));
    }
    Ok((None, injected))
}

#[cfg(test)]
mod tests {
    use super::super::GenerateRequest;
    use super::diagnostic_repair_req;
    use mr_summarize::text::Language;

    #[test]
    fn diagnostic_repair_distinguishes_truncation_from_malformed_json() {
        let base = GenerateRequest {
            model_path: Default::default(),
            system: String::new(),
            prompt: "p".into(),
            max_tokens: 512,
            temperature: 0.2,
            top_p: 0.9,
            repeat_penalty: 1.05,
            presence_penalty: Some(0.25),
            seed: 42,
            n_ctx: 8192,
            threads: 4,
            stop: Vec::new(),
            grammar: None,
        };
        let trunc = diagnostic_repair_req(&base, true, Language::Ru);
        assert_eq!(trunc.seed, 43);
        assert_eq!(trunc.temperature, 0.1);
        assert!(trunc.prompt.contains("оборвался по лимиту"));

        let bad = diagnostic_repair_req(&base, false, Language::En);
        assert!(bad.prompt.contains("invalid JSON"));
    }
}
