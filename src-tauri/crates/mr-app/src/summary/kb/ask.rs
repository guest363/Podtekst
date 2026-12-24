use std::path::PathBuf;

use mr_summarize::qa::{build_kb_qa_prompt, extract_citations, strip_citation_markers, KbChunkRef};

use super::super::backend::{CancelToken, GenerateRequest};
use super::super::config;
use super::super::ensure_enabled;
use super::super::qa::{acquire_qa_slot, resolve_qa_model, QaBackend};
use super::super::sidecar;
use super::super::stream;
use super::super::ApiError;
use super::search::search_inner;
use super::{KbEvent, KbSearchInput, KbSearchResponse, KbSearchResult, PreparedKbAsk};

pub fn prepare_ask(input: KbSearchInput, recording: bool) -> Result<PreparedKbAsk, ApiError> {
    ensure_enabled()?;
    if input.query.trim().is_empty() {
        return Err(ApiError::new(400, "empty_question", "Введите вопрос."));
    }
    let (cancel, guard) = acquire_qa_slot(recording)?;
    let (model_path, model_sha, threads) = resolve_qa_model()?;
    Ok(PreparedKbAsk {
        query: input.query,
        strategy: input.strategy,
        speaker: input.speaker,
        date_from: input.date_from,
        limit: input.limit.clamp(1, 24),
        model_path,
        model_sha,
        threads,
        cancel,
        _guard: guard,
    })
}

fn fmt_clock(sec: f64) -> String {
    let total = sec.max(0.0).round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

pub fn stream_ask(prepared: PreparedKbAsk, mut send: impl FnMut(KbEvent) -> bool) {
    if !send(KbEvent::Stage {
        phase: "retrieve",
        pct: None,
        label: "Ищу фрагменты в архиве встреч…".to_string(),
    }) {
        prepared.cancel.cancel();
        return;
    }

    let search_res = match retrieve_chunks(&prepared) {
        Ok(res) => res,
        Err(err) => {
            let _ = send(KbEvent::Error {
                code: err.code,
                error: err.message,
            });
            return;
        }
    };

    if prepared.cancel.is_cancelled() {
        let _ = send(KbEvent::Error {
            code: "cancelled",
            error: "Генерация остановлена.".to_string(),
        });
        return;
    }

    if search_res.results.is_empty() {
        let (meta, done) = empty_archive_events(&search_res);
        let _ = send(meta);
        let _ = send(done);
        return;
    }

    let mut backend = match QaBackend::open(prepared.model_sha.clone(), prepared.threads) {
        Ok(b) => b,
        Err(msg) => {
            let _ = send(KbEvent::Error {
                code: "runtime_missing",
                error: msg,
            });
            return;
        }
    };
    let n_ctx = backend.effective_n_ctx(config::context_tokens());
    let used_results = select_chunks_in_budget(search_res.results, n_ctx);

    if !send(KbEvent::Meta {
        strategy_used: search_res.strategy_used.clone(),
        vectors_ready: search_res.vectors_ready,
        chunks: used_results.clone(),
    }) {
        prepared.cancel.cancel();
        return;
    }

    let (system, prompt) = build_kb_prompt(&prepared.query, &used_results);
    let sidecar_loaded =
        sidecar::loaded_model_sha().as_deref() == Some(prepared.model_sha.as_str());
    if !send(initial_stage(sidecar_loaded)) {
        prepared.cancel.cancel();
        return;
    }

    let req = build_generate_request(prepared.model_path, system, prompt, n_ctx, prepared.threads);
    stream_generation(
        &mut backend,
        &req,
        &prepared.cancel,
        used_results.len(),
        &mut send,
    );
}

fn retrieve_chunks(prepared: &PreparedKbAsk) -> Result<KbSearchResponse, ApiError> {
    // Не запускаем фоновую доиндексацию ONNX, пока слот генерации держит llama-server.
    search_inner(
        &KbSearchInput {
            query: prepared.query.clone(),
            strategy: prepared.strategy.clone(),
            speaker: prepared.speaker.clone(),
            date_from: prepared.date_from.clone(),
            limit: prepared.limit,
        },
        false,
    )
}

fn empty_archive_events(search_res: &KbSearchResponse) -> (KbEvent, KbEvent) {
    (
        KbEvent::Meta {
            strategy_used: search_res.strategy_used.clone(),
            vectors_ready: search_res.vectors_ready,
            chunks: Vec::new(),
        },
        KbEvent::Done {
            text: "В архиве встреч не найдено релевантных фрагментов по этому запросу.".to_string(),
            cited_chunks: Vec::new(),
        },
    )
}

/// Динамический отбор: берём до 24 фрагментов в пределах бюджета n_ctx,
/// отсекая слабый хвост по оценке реранкера и относительному скору (минимум 3 оставляем).
pub(super) fn select_chunks_in_budget(
    results: Vec<KbSearchResult>,
    n_ctx: u32,
) -> Vec<KbSearchResult> {
    let char_budget = (n_ctx.saturating_sub(1400) as usize)
        .saturating_mul(2)
        .max(4_000);
    let best_score = results.first().map(|r| r.score).unwrap_or(0.0);
    let min_score = best_score * 0.55;
    let mut used_chars = 0usize;
    let mut used_results = Vec::with_capacity(results.len());
    for (idx, r) in results.into_iter().enumerate() {
        if idx >= 3 {
            let rr_ok = r.rerank_score.is_none_or(|rr| rr >= 0.45);
            if !rr_ok || r.score < min_score {
                continue;
            }
        }
        let chunk_chars = r.text.chars().count() + r.title.chars().count() + 80;
        if !used_results.is_empty() && used_chars + chunk_chars > char_budget {
            break;
        }
        used_chars += chunk_chars;
        used_results.push(r);
    }
    used_results
}

fn build_kb_prompt(query: &str, chunks: &[KbSearchResult]) -> (String, String) {
    let refs: Vec<KbChunkRef> = chunks
        .iter()
        .enumerate()
        .map(|(i, r)| KbChunkRef {
            ref_id: i + 1,
            title: r.title.clone(),
            date: r.date.clone(),
            time_label: fmt_clock(r.time_start),
            speakers: r.speakers.clone(),
            text: r.text.clone(),
        })
        .collect();
    build_kb_qa_prompt(query, &refs)
}

pub(super) fn initial_stage(sidecar_loaded: bool) -> KbEvent {
    if sidecar_loaded {
        KbEvent::Stage {
            phase: "prefill",
            pct: Some(5),
            label: "Читаю найденные фрагменты…".to_string(),
        }
    } else {
        KbEvent::Stage {
            phase: "load",
            pct: None,
            label: "Загружаю локальную модель…".to_string(),
        }
    }
}

fn build_generate_request(
    model_path: PathBuf,
    system: String,
    prompt: String,
    n_ctx: u32,
    threads: u32,
) -> GenerateRequest {
    GenerateRequest {
        model_path,
        system,
        prompt,
        max_tokens: 512,
        temperature: 0.2,
        top_p: 0.9,
        repeat_penalty: 1.15,
        presence_penalty: Some(0.4),
        seed: 42,
        n_ctx,
        threads,
        stop: vec!["<|im_end|>".to_string(), "<end_of_turn>".to_string()],
        grammar: None,
    }
}

fn stream_generation(
    backend: &mut QaBackend,
    req: &GenerateRequest,
    cancel: &CancelToken,
    total_chunks: usize,
    send: &mut impl FnMut(KbEvent) -> bool,
) {
    let mut on_event = |ev: stream::StreamEvent| match ev {
        stream::StreamEvent::Stage { pct, label } => send(KbEvent::Stage {
            phase: "prefill",
            pct: Some(pct),
            label,
        }),
        stream::StreamEvent::Delta(text) => send(KbEvent::Delta(text)),
        stream::StreamEvent::Error { code, error } => send(KbEvent::Error { code, error }),
    };
    if let Some(text) = stream::generate(backend, req, cancel, &mut on_event) {
        let cited_chunks: Vec<usize> = extract_citations(&text, total_chunks + 1)
            .into_iter()
            .filter(|&i| i >= 1)
            .collect();
        let clean = strip_citation_markers(&text);
        let _ = send(KbEvent::Done {
            text: clean,
            cited_chunks,
        });
    }
    backend.shutdown();
}
