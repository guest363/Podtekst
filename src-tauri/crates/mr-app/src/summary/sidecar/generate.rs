use std::io::{BufRead, BufReader, Read};

use super::helpers::{map_ureq, sanitize_output, EngineKind};
use super::load::auth;
use super::{kill_current, SidecarBackend};
use crate::summary::backend::{BackendError, BackendEvent, CancelToken, GenerateRequest, Phase};
use crate::summary::config;

/// Жёсткий потолок SSE: даже бесконечный поток не съест память.
const STREAM_CEILING: usize = 4 * 1024 * 1024;
/// Байт SSE на один токен с запасом на UTF-8 и служебный JSON.
const STREAM_BYTES_PER_TOKEN: usize = 512;
const STREAM_PREFILL_BYTES: usize = 64 * 1024;

impl SidecarBackend {
    pub(super) fn run_generate(
        &mut self,
        req: &GenerateRequest,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(BackendEvent),
    ) -> Result<String, BackendError> {
        let (port, token) = self.connection(req, cancel)?;
        let (text, truncated) = send_completion(
            &self.http_generate,
            port,
            &token,
            req,
            self.engine,
            cancel,
            on_event,
        )
        .inspect_err(|_| {
            self.probed = None;
        })?;
        self.record_truncation(truncated);
        Ok(text)
    }

    pub(in crate::summary) fn generate_streaming(
        &mut self,
        req: &GenerateRequest,
        cancel: &CancelToken,
        on_prefill: &mut dyn FnMut(u64, u64),
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String, BackendError> {
        let mut emitted = false;
        let result = {
            let mut tracked = |chunk: &str| {
                emitted = true;
                on_delta(chunk);
            };
            self.run_generate_streaming(req, cancel, on_prefill, &mut tracked)
        };
        match result {
            Ok(text) => Ok(text),
            Err(BackendError::Crashed)
                if !emitted && self.gpu_layers > 0 && self.fallback.is_some() =>
            {
                crate::note!("summary: GPU streaming crashed, CPU retry");
                kill_current();
                self.switch_to_cpu(req.n_ctx);
                self.ensure_context(req, cancel)?;
                self.run_generate_streaming(req, cancel, on_prefill, on_delta)
            }
            Err(error) => Err(error),
        }
    }

    fn run_generate_streaming(
        &mut self,
        req: &GenerateRequest,
        cancel: &CancelToken,
        on_prefill: &mut dyn FnMut(u64, u64),
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String, BackendError> {
        let (port, token) = self.connection(req, cancel)?;
        let mut noop = |_| {};
        let (text, truncated) = send_completion_with_delta(
            &self.http_generate,
            port,
            &token,
            req,
            self.engine,
            cancel,
            &mut noop,
            Some(on_prefill),
            Some(on_delta),
        )
        .inspect_err(|_| {
            self.probed = None;
        })?;
        self.record_truncation(truncated);
        Ok(text)
    }

    pub(super) fn record_truncation(&mut self, truncated: bool) {
        self.last_truncated = truncated;
        if truncated {
            self.truncated_generations += 1;
            crate::note!("summary: completion truncated by max_tokens (finish_reason=length)");
        }
    }
}

pub(super) fn send_completion(
    agent: &ureq::Agent,
    port: u16,
    token: &str,
    req: &GenerateRequest,
    engine: EngineKind,
    cancel: &CancelToken,
    on_event: &mut dyn FnMut(BackendEvent),
) -> Result<(String, bool), BackendError> {
    send_completion_with_delta(
        agent, port, token, req, engine, cancel, on_event, None, None,
    )
}

#[allow(clippy::too_many_arguments)]
fn send_completion_with_delta(
    agent: &ureq::Agent,
    port: u16,
    token: &str,
    req: &GenerateRequest,
    engine: EngineKind,
    cancel: &CancelToken,
    on_event: &mut dyn FnMut(BackendEvent),
    on_prefill: Option<&mut dyn FnMut(u64, u64)>,
    on_delta: Option<&mut dyn FnMut(&str)>,
) -> Result<(String, bool), BackendError> {
    let response = agent
        .post(&format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .set("Content-Type", "application/json")
        .set("Authorization", &auth(token))
        .send_string(&completion_body(req, true, engine).to_string())
        .map_err(|error| {
            if cancel.is_cancelled() {
                BackendError::Cancelled
            } else {
                map_ureq(error)
            }
        })?;
    on_event(BackendEvent {
        phase: Phase::Generate,
        tokens_done: 0,
        tokens_total: req.max_tokens,
    });
    let cap = stream_cap(req.max_tokens);
    let reader = BufReader::new(response.into_reader().take(cap as u64 + 1));
    let (text, finish_reason) = read_stream_inner(
        reader,
        req.max_tokens,
        cap,
        cancel,
        on_event,
        on_prefill,
        on_delta,
    )?;
    let truncated = finish_reason.as_deref() == Some("length");
    Ok((sanitize_output(&text), truncated))
}

pub(super) fn stream_cap(max_tokens: u32) -> usize {
    (max_tokens as usize)
        .saturating_mul(STREAM_BYTES_PER_TOKEN)
        .saturating_add(STREAM_PREFILL_BYTES)
        .clamp(256 * 1024, STREAM_CEILING)
}

pub(super) fn completion_body(
    req: &GenerateRequest,
    include_grammar: bool,
    engine: EngineKind,
) -> serde_json::Value {
    let mut body = serde_json::json!({
        "model": config::model_id(),
        "messages": [
            {"role": "system", "content": req.system},
            {"role": "user", "content": req.prompt},
        ],
        "max_tokens": req.max_tokens,
        "temperature": req.temperature,
        "top_p": req.top_p,
        "repeat_penalty": req.repeat_penalty,
        "seed": req.seed,
        "stream": true,
    });
    if !req.stop.is_empty() || engine == EngineKind::LlamaCpp {
        body["stop"] = serde_json::json!(req.stop);
    }
    if engine == EngineKind::LlamaCpp {
        // Переиспользование KV-кэша общего системного промпта и списка спикеров между чанками.
        body["cache_prompt"] = serde_json::json!(true);
        body["return_progress"] = serde_json::json!(true);
        body["sse_ping_interval"] = serde_json::json!(30);
    } else {
        body["reasoning_effort"] = serde_json::json!("none");
        body["chat_template_kwargs"] = serde_json::json!({"enable_thinking": false});
    }
    if let Some(pp) = req.presence_penalty {
        body["presence_penalty"] = serde_json::json!(pp);
    }
    if include_grammar {
        if let Some(grammar) = req.grammar.as_deref() {
            body["grammar"] = serde_json::Value::String(grammar.to_owned());
        }
    }
    body
}

#[cfg(test)]
pub(super) fn read_stream_with_meta<R: BufRead>(
    reader: R,
    max_tokens: u32,
    cap: usize,
    cancel: &CancelToken,
    on_event: &mut dyn FnMut(BackendEvent),
) -> Result<(String, Option<String>), BackendError> {
    read_stream_inner(reader, max_tokens, cap, cancel, on_event, None, None)
}

fn read_stream_inner<R: BufRead>(
    reader: R,
    max_tokens: u32,
    cap: usize,
    cancel: &CancelToken,
    on_event: &mut dyn FnMut(BackendEvent),
    mut on_prefill: Option<&mut dyn FnMut(u64, u64)>,
    mut on_delta: Option<&mut dyn FnMut(&str)>,
) -> Result<(String, Option<String>), BackendError> {
    let mut text = String::new();
    let mut bytes = 0usize;
    let mut done = 0u32;
    let mut prefilled = 0u64;
    let mut finish_reason: Option<String> = None;
    let mut finished = false;
    for line in reader.lines() {
        cancel.check()?;
        let line = line.map_err(|_| {
            if cancel.is_cancelled() {
                BackendError::Cancelled
            } else {
                BackendError::Crashed
            }
        })?;
        bytes += line.len() + 1;
        if bytes > cap {
            return Err(BackendError::Crashed);
        }
        let Some(payload) = line.strip_prefix("data:").map(str::trim_start) else {
            continue;
        };
        if payload.trim() == "[DONE]" {
            finished = true;
            break;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
            continue;
        };
        if let Some(processed) = value
            .pointer("/prompt_progress/processed")
            .and_then(|value| value.as_u64())
            .filter(|processed| *processed > prefilled)
        {
            prefilled = processed;
            if let Some(cb) = on_prefill.as_deref_mut() {
                let total = value
                    .pointer("/prompt_progress/total")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(processed);
                cb(processed, total);
            }
            on_event(BackendEvent {
                phase: Phase::Generate,
                tokens_done: done,
                tokens_total: max_tokens,
            });
        }
        if let Some(reason) = value
            .pointer("/choices/0/finish_reason")
            .and_then(|v| v.as_str())
        {
            finish_reason = Some(reason.to_owned());
        }
        if let Some(delta) = value
            .pointer("/choices/0/delta/content")
            .and_then(|v| v.as_str())
        {
            text.push_str(delta);
            if let Some(cb) = on_delta.as_deref_mut() {
                cb(delta);
            }
            done += 1;
            if done.is_multiple_of(8) {
                on_event(BackendEvent {
                    phase: Phase::Generate,
                    tokens_done: done,
                    tokens_total: max_tokens,
                });
            }
        }
    }
    if !finished {
        return Err(BackendError::Crashed);
    }
    on_event(BackendEvent {
        phase: Phase::Generate,
        tokens_done: max_tokens,
        tokens_total: max_tokens,
    });
    Ok((text, finish_reason))
}
