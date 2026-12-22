use std::time::Instant;

use mr_summarize::artifact::{
    ArtifactClassification, Generator, PresetInfo, Provenance, SummaryArtifact, SummaryBody,
    Timings, Warning,
};
use mr_summarize::{
    parse, preset, prompt, text, ClaimVerifier, Detail, NoReranker, PairScorer, Transcript,
    VerifyCandidate, VerifyVerdict,
};

use super::backend::{
    BackendError, BackendEvent, BackendInfo, CancelToken, GenerateRequest, Phase, SummaryBackend,
};
use super::config::{self, RUNTIME_COMMIT};
use super::store::Paths;

mod budget;
mod structured_map;

const SHORT_SOURCE_CHARS: usize = 12_000;

pub struct JobSpec {
    pub paths: Paths,
    pub preset_id: String,
    pub detail: Detail,
    pub confirmed_sensitive: bool,
    pub allow_downgrade: bool,
    pub force: bool,
    pub model_sha: String,
}

pub struct PipelineOutput {
    pub artifact: SummaryArtifact,
    pub md_written: bool,
}

fn map_backend(error: BackendError) -> super::SummaryJobError {
    match error {
        BackendError::Cancelled => super::SummaryJobError::Cancelled,
        BackendError::Load(_) => super::SummaryJobError::ModelLoad,
        BackendError::Oom => super::SummaryJobError::Oom,
        BackendError::Crashed => super::SummaryJobError::BackendCrashed,
        BackendError::Http(message) => super::SummaryJobError::Internal(message),
    }
}

pub fn run(
    spec: &JobSpec,
    backend: &mut dyn SummaryBackend,
    cancel: &CancelToken,
    on_event: &mut dyn FnMut(BackendEvent),
) -> Result<PipelineOutput, super::SummaryJobError> {
    let started = Instant::now();
    let source = super::cache::read(&spec.paths).map_err(|e| match e {
        super::store::StoreError::TooShort => super::SummaryJobError::TooShort,
        super::store::StoreError::NoTranscript => super::SummaryJobError::NoTranscript,
        _ => super::SummaryJobError::NoText,
    })?;
    let raw_transcript = &source.transcript;
    let preset_owned = super::catalog::resolve_preset(&spec.preset_id)
        .ok_or(super::SummaryJobError::InvalidPreset)?;
    let preset = &preset_owned;
    let rev = source.rev.clone();
    let hotwords = crate::config::effective_hotwords();
    let transcript_owned =
        mr_summarize::text::respell_transcript_with_hotwords(raw_transcript, &hotwords);
    let transcript = &transcript_owned;
    let respelled_rev = if hotwords.is_empty() {
        rev.clone()
    } else {
        mr_summarize::artifact::source_rev(&transcript.utterances)
    };
    let language = mr_summarize::text::language_of(&transcript.full_text());
    let output_language = if language == text::Language::En {
        text::Language::En
    } else {
        text::Language::Ru
    };
    let (classification, _) = super::cache::classify_cached(&source);
    let mut info = backend.probe().map_err(map_backend)?;
    cancel.check().map_err(map_backend)?;

    on_event(BackendEvent {
        phase: Phase::Load,
        tokens_done: 0,
        tokens_total: 0,
    });
    let prepare_started = Instant::now();
    on_event(BackendEvent {
        phase: Phase::Prepare,
        tokens_done: 0,
        tokens_total: 0,
    });
    let chars = transcript.total_chars();
    let max_tokens = effective_max_tokens(spec.detail, chars);
    let mut warnings: Vec<Warning> = Vec::new();
    if source.short {
        warnings.push(Warning::ShortSource);
    }
    if super::memory::logical_cores() < 4 {
        warnings.push(Warning::SlowHardware);
    }
    if language == text::Language::Other {
        warnings.push(Warning::LanguageMixed);
    }
    if spec.detail == Detail::Long && chars <= SHORT_SOURCE_CHARS {
        warnings.push(Warning::DetailLongShortSource);
    }

    let mut retry = RetryState::default();
    let mut truncated = false;
    let mut coverage = 1.0f64;
    let mut chunk_count = 1usize;
    let mut reduce_levels = 0usize;
    let plan = {
        let ctx = GenCtx {
            info: &info,
            detail: spec.detail,
            max_tokens,
            cancel,
            on_event: &mut *on_event,
            retry: &mut retry,
            language,
        };
        budget::plan(backend, preset, transcript, chars, &ctx)?
    };
    // Повторный probe подхватывает урезанный контекст после аварийного отката с GPU на CPU.
    info = backend.probe().map_err(map_backend)?;
    let mut ctx = GenCtx {
        info: &info,
        detail: spec.detail,
        max_tokens,
        cancel,
        on_event: &mut *on_event,
        retry: &mut retry,
        language,
    };
    let prepare_load_ms = backend.last_load_ms();
    let prepare_ms = (prepare_started.elapsed().as_millis() as u64).saturating_sub(prepare_load_ms);
    let generate_started = Instant::now();
    // Прогреваем ONNX-реранкер в фоне параллельно с генерацией, чтобы скрыть его холодную загрузку.
    let reranker_warmup = spawn_reranker_warmup(&info.runtime);
    let single = matches!(&plan, budget::Plan::Single(_));
    let (parsed, last_request) = match plan {
        budget::Plan::Single(prompt) => {
            let generated = generate_with_retry(
                backend,
                prompt,
                preset,
                output_language,
                transcript,
                &mut ctx,
            )?;
            (generated.parsed, Some(generated.prompt))
        }
        budget::Plan::Map(plan) => {
            coverage = plan.coverage;
            truncated = coverage < 1.0;
            chunk_count = plan.requests.len();
            reduce_levels = 1;
            let cache_key = if !spec.force && chunk_count > 1 && info.runtime != "fake" {
                Some(super::cache::reconciled_key(
                    &respelled_rev,
                    preset,
                    spec.detail,
                    output_language,
                    &spec.model_sha,
                    info.n_ctx,
                ))
            } else {
                None
            };
            let parsed = structured_map::run_structured_map(
                backend,
                preset,
                transcript,
                plan,
                output_language,
                &mut ctx,
                &mut warnings,
                cache_key.as_deref(),
            )?;
            (parsed, None)
        }
    };
    if parsed.injection_flagged > 0 && !warnings.contains(&Warning::InjectionSuspected) {
        warnings.push(Warning::InjectionSuspected);
    }

    (ctx.on_event)(BackendEvent {
        phase: Phase::Verify,
        tokens_done: 0,
        tokens_total: 0,
    });
    let mut verify_ms = 0u64;
    let started_grounding = Instant::now();
    if let Some(handle) = reranker_warmup {
        let _ = handle.join();
    }
    let mut scorer = build_pair_scorer(&info.runtime);
    let verify_nonce = prompt::new_nonce(&transcript.utterances);
    let mut grounded = {
        let mut verifier = BackendClaimVerifier {
            backend,
            info: &info,
            cancel,
            on_event: &mut *ctx.on_event,
            verify_nonce: &verify_nonce,
        };
        mr_summarize::grounding::ground_with_verifier(
            &parsed,
            transcript,
            preset,
            spec.detail,
            output_language,
            scorer.as_mut(),
            &mut verifier,
        )
    };
    cancel.check().map_err(map_backend)?;
    verify_ms += started_grounding.elapsed().as_millis() as u64;
    let count_items = |grounded: &mr_summarize::grounding::GroundedSummary| -> usize {
        grounded
            .sections
            .iter()
            .map(|s| {
                if preset.hide_empty {
                    s.items.len()
                } else {
                    s.items
                        .iter()
                        .filter(|it| !mr_summarize::parse::is_absence_item(&s.id, s.role, &it.text))
                        .count()
                }
            })
            .sum()
    };
    let mut items_total = count_items(&grounded);
    let decision_role = preset::SectionRole::Decision;
    let decision_cue = preset
        .sections
        .iter()
        .any(|section| section.role == decision_role)
        && mr_summarize::grounding::has_decision_cue(transcript);
    let decisions_empty = |grounded: &mr_summarize::grounding::GroundedSummary| {
        !grounded
            .sections
            .iter()
            .any(|section| section.role == decision_role && !section.items.is_empty())
    };
    let parsed_had_decisions = parsed
        .sections
        .iter()
        .any(|s| s.role == decision_role && !s.items.is_empty());
    let thin = items_total == 0 || (chars >= 1000 && items_total < 2);
    // В single-pass при валидном полном JSON не перезапускаем генерацию ради decision_missed.
    let decision_missed = single
        && spec.detail != Detail::Short
        && decision_cue
        && decisions_empty(&grounded)
        && !parsed_had_decisions
        && (info.runtime == "fake" || parsed.parser_recovered > 0);
    if let Some(last_request) = last_request.filter(|_| thin || decision_missed) {
        let repair = repair_request(&last_request.req, thin, decision_missed, output_language);
        let repaired = match budget::fits(backend, &repair, cancel, 0) {
            Ok(true) => {
                ctx.retry.retries += 1;
                ctx.retry.reason = Some(
                    match (thin, decision_missed) {
                        (true, true) => "output_thin,decision_missed",
                        (true, false) => "output_thin",
                        _ => "decision_missed",
                    }
                    .to_string(),
                );
                Some(backend.generate(&repair, cancel, &mut *ctx.on_event))
            }
            Ok(false) => None,
            Err(error) if thin || error == super::SummaryJobError::Cancelled => return Err(error),
            Err(_) => None,
        };
        match repaired {
            Some(Ok(out)) => {
                let (out, injected) = screen_output(out, &last_request.nonce);
                match parse_single_pass_output(
                    &out,
                    preset,
                    output_language,
                    &transcript.utterances,
                ) {
                    Ok(mut parsed2) => {
                        if injected {
                            mark_injection(&mut parsed2);
                        }
                        let retry_grounding = Instant::now();
                        let grounded2 = {
                            let mut verifier = BackendClaimVerifier {
                                backend,
                                info: &info,
                                cancel,
                                on_event: &mut *ctx.on_event,
                                verify_nonce: &verify_nonce,
                            };
                            mr_summarize::grounding::ground_with_verifier(
                                &parsed2,
                                transcript,
                                preset,
                                spec.detail,
                                output_language,
                                scorer.as_mut(),
                                &mut verifier,
                            )
                        };
                        cancel.check().map_err(map_backend)?;
                        verify_ms += retry_grounding.elapsed().as_millis() as u64;
                        let items2 = count_items(&grounded2);
                        let thin2 = items2 == 0 || (chars >= 1000 && items2 < 2);
                        if thin2 {
                            if thin {
                                return Err(super::SummaryJobError::OutputThin);
                            }
                        } else if thin || !decision_missed || !decisions_empty(&grounded2) {
                            grounded = grounded2;
                            items_total = items2;
                        }
                    }
                    Err(_) => {
                        if thin {
                            return Err(super::SummaryJobError::OutputThin);
                        }
                    }
                }
            }
            Some(Err(BackendError::Cancelled)) => {
                return Err(super::SummaryJobError::Cancelled);
            }
            Some(Err(error)) if thin => return Err(map_backend(error)),
            Some(Err(_)) | None => {}
        }
    }
    if items_total == 0 || (chars >= 1000 && items_total < 2) {
        return Err(super::SummaryJobError::OutputThin);
    }
    if decision_cue && decisions_empty(&grounded) {
        warnings.push(Warning::DecisionMissed);
    }
    let final_info = backend.probe().unwrap_or_else(|_| info.clone());
    let load_ms = backend.last_load_ms();
    let generation_elapsed = generate_started.elapsed().as_millis() as u64;
    let generate_ms = generation_elapsed
        .saturating_sub(verify_ms.saturating_add(load_ms.saturating_sub(prepare_load_ms)));
    warnings.extend(grounded.warnings.iter().cloned());
    if truncated {
        warnings.push(Warning::Truncated);
    }
    if coverage < 0.99 && !truncated {
        warnings.push(Warning::CoverageLow);
    }
    warnings.sort_by_key(|w| format!("{w:?}"));
    warnings.dedup();

    let truncated_generations = backend.truncated_generations();
    let total_ms = started.elapsed().as_millis() as u64;
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut artifact = SummaryArtifact {
        schema: mr_summarize::artifact::SCHEMA.to_string(),
        schema_minor: mr_summarize::artifact::SCHEMA_MINOR,
        id: super::id::new_job_id(),
        generated_at: now.clone(),
        source: mr_summarize::artifact::source_info(raw_transcript, rev),
        classification: ArtifactClassification::from_classification(
            &classification,
            now,
            classification.preset_id.as_deref() != Some(spec.preset_id.as_str()),
        ),
        preset: PresetInfo::from_preset(preset, spec.confirmed_sensitive, output_language),
        detail: spec.detail,
        output_language,
        generator: Generator {
            runtime: final_info.runtime.clone(),
            runtime_commit: if final_info.runtime == "fake" {
                "fake".to_string()
            } else if final_info.commit.is_empty() {
                RUNTIME_COMMIT.to_string()
            } else {
                final_info.commit.clone()
            },
            backend: "sidecar".to_string(),
            model_id: config::model_id().to_string(),
            model_title: if output_language == text::Language::En {
                config::model_title_en().to_string()
            } else {
                config::model_title().to_string()
            },
            model_sha256: spec.model_sha.clone(),
            quant: config::model_quant().to_string(),
            context: final_info.n_ctx,
            threads: final_info.threads,
            temperature: 0.2,
            top_p: 0.9,
            repeat_penalty: 1.05,
            max_tokens,
            seed: 42,
            prompt_version: preset.prompt_version.to_string(),
            duration_ms: total_ms,
            timings_ms: Timings {
                load: load_ms,
                prepare: prepare_ms,
                generate: generate_ms,
                verify: verify_ms,
                total: total_ms,
            },
        },
        summary: SummaryBody {
            sections: grounded.sections,
            warnings,
            truncated,
            coverage,
            items_total,
        },
        provenance: Provenance {
            mode: if single { "single_pass" } else { "map_reduce" }.to_string(),
            chunks: chunk_count,
            reduce_levels,
            items_dropped: grounded.items_dropped,
            soft_claims_dropped: grounded.soft_claims_dropped,
            parser_retries: retry.retries,
            parser_recovered: grounded.parser_recovered,
            retry_reason: retry.reason,
            truncated_generations,
        },
    };
    artifact
        .enforce_caps()
        .map_err(|_| super::SummaryJobError::OutputCapped)?;
    // Точка невозврата: после этой проверки отмена игнорируется до терминального
    // события.
    cancel.check().map_err(map_backend)?;
    // Расшифровка могла измениться, пока модель работала.
    let current = std::fs::read_to_string(&spec.paths.transcript)
        .ok()
        .and_then(|text| Transcript::from_json(&text).ok())
        .map(|t| mr_summarize::artifact::source_rev(&t.utterances));
    if current.as_deref() != Some(artifact.source.rev.as_str()) {
        return Err(super::SummaryJobError::StaleSource);
    }
    match super::store::inspect(&spec.paths) {
        super::store::State::Corrupt => super::store::backup_corrupt(&spec.paths)
            .map_err(|e| super::SummaryJobError::Internal(e.code().to_string()))?,
        super::store::State::Unsupported if spec.allow_downgrade && spec.force => {
            super::store::backup_newer(&spec.paths)
                .map_err(|e| super::SummaryJobError::Internal(e.code().to_string()))?
        }
        super::store::State::Unsupported => return Err(super::SummaryJobError::SchemaUnsupported),
        _ => {}
    }
    let md_written = match super::store::write(&spec.paths, &artifact) {
        Ok(written) => written,
        Err(super::store::StoreError::OutputCapped) => {
            return Err(super::SummaryJobError::OutputCapped)
        }
        Err(e) => return Err(super::SummaryJobError::Internal(e.code().to_string())),
    };
    if !md_written {
        artifact.summary.warnings.push(Warning::MdWriteFailed);
        // JSON уже валиден; повторная запись сохраняет warning для reopen.
        if let Ok(json) = artifact.to_json() {
            let _ = crate::fsutil::write_atomic_private(&spec.paths.json, json.as_bytes());
        }
    }
    Ok(PipelineOutput {
        artifact,
        md_written,
    })
}

#[derive(Default)]
struct RetryState {
    retries: usize,
    reason: Option<String>,
}

struct GenCtx<'a> {
    info: &'a BackendInfo,
    detail: Detail,
    max_tokens: u32,
    cancel: &'a CancelToken,
    on_event: &'a mut dyn FnMut(BackendEvent),
    retry: &'a mut RetryState,
    language: text::Language,
}

#[derive(Clone)]
struct PromptRequest {
    req: GenerateRequest,
    nonce: String,
}

struct Generated {
    parsed: mr_summarize::parse::ParsedSummary,
    prompt: PromptRequest,
}

fn screen_output(mut out: String, nonce: &str) -> (String, bool) {
    if !prompt::nonce_in_output(&out, nonce) {
        return (out, false);
    }
    out = out
        .lines()
        .filter(|line| !line.contains(nonce))
        .collect::<Vec<_>>()
        .join("\n");
    (out, true)
}

fn mark_injection(parsed: &mut mr_summarize::parse::ParsedSummary) {
    parsed.injection_flagged += 1;
    if !parsed.warnings.contains(&Warning::InjectionSuspected) {
        parsed.warnings.push(Warning::InjectionSuspected);
    }
}

fn parse_single_pass_output(
    raw: &str,
    preset: &preset::Preset,
    language: text::Language,
    utterances: &[mr_summarize::Utterance],
) -> Result<parse::ParsedSummary, mr_summarize::SummaryError> {
    let trimmed = raw.trim_start();
    if trimmed.starts_with('{') || trimmed.starts_with("```") && trimmed.contains('{') {
        mr_summarize::structured::parse_single_pass_json(preset, language, utterances, raw)
    } else {
        parse::parse(raw, preset)
    }
}

fn generate_with_retry(
    backend: &mut dyn SummaryBackend,
    prompt_request: PromptRequest,
    preset: &preset::Preset,
    output_language: text::Language,
    transcript: &Transcript,
    ctx: &mut GenCtx<'_>,
) -> Result<Generated, super::SummaryJobError> {
    let (out, injected) = screen_output(
        backend
            .generate(&prompt_request.req, ctx.cancel, ctx.on_event)
            .map_err(map_backend)?,
        &prompt_request.nonce,
    );
    // Плоский ответ и оборванный JSON со спасёнными секциями разбираются без повторного прогона,
    // но если поток оборвался по max_tokens и ответ пустой/частичный — запускаем retry.
    let truncated_single = backend.last_truncated();
    let first_parsed =
        parse_single_pass_output(&out, preset, output_language, &transcript.utterances);
    match first_parsed {
        Ok(mut parsed) if !truncated_single => {
            if injected {
                mark_injection(&mut parsed);
            }
            Ok(Generated {
                parsed,
                prompt: prompt_request,
            })
        }
        salvaged => {
            let repair = PromptRequest {
                req: structured_map::diagnostic_repair_req(
                    &prompt_request.req,
                    truncated_single,
                    output_language,
                ),
                nonce: prompt_request.nonce.clone(),
            };
            if !budget::fits(backend, &repair.req, ctx.cancel, budget::REPAIR_RESERVE)? {
                if let Ok(mut parsed) = salvaged {
                    if injected {
                        mark_injection(&mut parsed);
                    }
                    return Ok(Generated {
                        parsed,
                        prompt: prompt_request,
                    });
                }
                return Err(super::SummaryJobError::InvalidOutput);
            }
            ctx.retry.retries += 1;
            ctx.retry.reason = Some("invalid_output".to_string());
            let (repaired, injected2) = screen_output(
                backend
                    .generate(&repair.req, ctx.cancel, ctx.on_event)
                    .map_err(map_backend)?,
                &repair.nonce,
            );
            match parse_single_pass_output(
                &repaired,
                preset,
                output_language,
                &transcript.utterances,
            ) {
                Ok(mut parsed) => {
                    if injected2 {
                        mark_injection(&mut parsed);
                    }
                    Ok(Generated {
                        parsed,
                        prompt: repair,
                    })
                }
                Err(_) => {
                    if let Ok(mut parsed) = salvaged {
                        if injected {
                            mark_injection(&mut parsed);
                        }
                        return Ok(Generated {
                            parsed,
                            prompt: prompt_request,
                        });
                    }
                    Err(super::SummaryJobError::InvalidOutput)
                }
            }
        }
    }
}

struct BackendClaimVerifier<'a> {
    backend: &'a mut dyn SummaryBackend,
    info: &'a BackendInfo,
    cancel: &'a CancelToken,
    on_event: &'a mut dyn FnMut(BackendEvent),
    verify_nonce: &'a str,
}

impl BackendClaimVerifier<'_> {
    fn build_request(
        &self,
        candidates: &[VerifyCandidate],
        transcript: &Transcript,
        preset: &preset::Preset,
        language: text::Language,
    ) -> PromptRequest {
        let verify_prompt = prompt::build_verify_with_nonce(
            preset,
            &transcript.utterances,
            candidates,
            language,
            self.verify_nonce,
        );
        let grammar = if candidates.len() == 1 {
            prompt::verify_grammar(candidates[0].kind)
        } else {
            prompt::verify_batch_grammar(candidates)
        };
        // Короткая цитата 3–8 слов + статус + поля укладываются в 160 токенов на пункт.
        let verify_max_tokens = (candidates.len() as u32).saturating_mul(160).max(224);
        let mut req = request(self.info, verify_prompt, verify_max_tokens, Some(grammar));
        req.req.temperature = 0.0;
        req.req.top_p = 1.0;
        req.req.repeat_penalty = 1.0;
        req.req.presence_penalty = None;
        req
    }
}

impl ClaimVerifier for BackendClaimVerifier<'_> {
    fn is_active(&self) -> bool {
        // FakeBackend в контрактных тестах имитирует только генерацию Markdown.
        self.info.runtime != "fake"
    }

    fn verify_claims(
        &mut self,
        candidates: &[VerifyCandidate],
        transcript: &Transcript,
        preset: &preset::Preset,
        language: text::Language,
    ) -> Result<Vec<VerifyVerdict>, String> {
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        self.cancel.check().map_err(|_| "cancelled".to_string())?;
        let req = self.build_request(candidates, transcript, preset, language);
        if !budget::fits(self.backend, &req.req, self.cancel, 0).unwrap_or(false) {
            return Err("verify prompt exceeds context".to_string());
        }
        let mut forward = |mut ev: BackendEvent| {
            ev.phase = Phase::Verify;
            (self.on_event)(ev);
        };
        let raw = self
            .backend
            .generate(&req.req, self.cancel, &mut forward)
            .map_err(|e| format!("{e:?}"))?;
        let (clean, _) = screen_output(raw, &req.nonce);
        mr_summarize::grounding::parse_verdicts_json(&clean)
    }

    fn verify_claims_batches(
        &mut self,
        batches: &[&[VerifyCandidate]],
        transcript: &Transcript,
        preset: &preset::Preset,
        language: text::Language,
    ) -> Vec<Result<Vec<VerifyVerdict>, String>> {
        if batches.len() <= 1 || self.backend.parallel_slots() <= 1 {
            return batches
                .iter()
                .map(|batch| self.verify_claims(batch, transcript, preset, language))
                .collect();
        }
        let mut out: Vec<Option<Result<Vec<VerifyVerdict>, String>>> =
            (0..batches.len()).map(|_| None).collect();
        let mut runnable: Vec<(usize, PromptRequest)> = Vec::new();
        for (idx, batch) in batches.iter().enumerate() {
            if batch.is_empty() {
                out[idx] = Some(Ok(Vec::new()));
                continue;
            }
            if self.cancel.check().is_err() {
                out[idx] = Some(Err("cancelled".to_string()));
                continue;
            }
            let req = self.build_request(batch, transcript, preset, language);
            if !budget::fits(self.backend, &req.req, self.cancel, 0).unwrap_or(false) {
                out[idx] = Some(Err("verify prompt exceeds context".to_string()));
                continue;
            }
            runnable.push((idx, req));
        }
        if !runnable.is_empty() {
            let reqs: Vec<GenerateRequest> = runnable.iter().map(|(_, p)| p.req.clone()).collect();
            let mut forward = |mut ev: BackendEvent| {
                ev.phase = Phase::Verify;
                (self.on_event)(ev);
            };
            let raw_results = self
                .backend
                .generate_batch(&reqs, self.cancel, &mut forward);
            for ((idx, prompt_req), raw_res) in runnable.into_iter().zip(raw_results) {
                out[idx] = Some(match raw_res {
                    Ok(raw) => {
                        let (clean, _) = screen_output(raw, &prompt_req.nonce);
                        mr_summarize::grounding::parse_verdicts_json(&clean)
                    }
                    Err(e) => Err(format!("{e:?}")),
                });
            }
        }
        out.into_iter()
            .map(|r| r.unwrap_or_else(|| Err("verify batch skipped".to_string())))
            .collect()
    }
}

#[cfg(feature = "onnx")]
struct CachedReranker {
    dir: std::path::PathBuf,
    reranker: std::sync::Arc<std::sync::Mutex<mr_ml::onnx::BgeReranker>>,
}

#[cfg(feature = "onnx")]
static RERANKER_CACHE: std::sync::OnceLock<std::sync::Mutex<Option<CachedReranker>>> =
    std::sync::OnceLock::new();

#[cfg(feature = "onnx")]
struct OrtPairScorer {
    reranker: Option<std::sync::Arc<std::sync::Mutex<mr_ml::onnx::BgeReranker>>>,
}

#[cfg(feature = "onnx")]
impl PairScorer for OrtPairScorer {
    fn score_pairs(&mut self, pairs: &[(&str, &str)]) -> Result<Vec<f32>, String> {
        self.reranker
            .as_ref()
            .expect("reranker present until drop")
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .score_pairs(pairs)
    }
}

pub(super) fn clear_reranker_cache() {
    #[cfg(feature = "onnx")]
    if let Some(cache) = RERANKER_CACHE.get() {
        *cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

fn spawn_reranker_warmup(runtime: &str) -> Option<std::thread::JoinHandle<()>> {
    if runtime == "fake" {
        return None;
    }
    #[cfg(feature = "onnx")]
    {
        let (dir, from_env) = super::catalog::reranker_dir()?;
        let cache = RERANKER_CACHE.get_or_init(|| std::sync::Mutex::new(None));
        if cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|c| c.dir == dir)
        {
            return None;
        }
        let min_free = config::reranker_required_free_mb();
        let enough_ram = from_env
            || crate::sysmem::available_bytes()
                .is_none_or(|bytes| bytes / (1024 * 1024) >= min_free);
        if !enough_ram {
            return None;
        }
        std::thread::Builder::new()
            .name("summary-reranker-load".to_string())
            .spawn(move || {
                if let Ok(reranker) = mr_ml::onnx::BgeReranker::load(&dir) {
                    let cache = RERANKER_CACHE.get_or_init(|| std::sync::Mutex::new(None));
                    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.is_none() {
                        *guard = Some(CachedReranker {
                            dir,
                            reranker: std::sync::Arc::new(std::sync::Mutex::new(reranker)),
                        });
                    }
                }
            })
            .ok()
    }
    #[cfg(not(feature = "onnx"))]
    {
        None
    }
}

pub(super) fn build_pair_scorer(runtime: &str) -> Box<dyn PairScorer> {
    if runtime == "fake" {
        return Box::new(NoReranker);
    }
    #[cfg(feature = "onnx")]
    if let Some((dir, from_env)) = super::catalog::reranker_dir() {
        let cache = RERANKER_CACHE.get_or_init(|| std::sync::Mutex::new(None));
        {
            let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref() {
                Some(cached) if cached.dir == dir => {
                    return Box::new(OrtPairScorer {
                        reranker: Some(cached.reranker.clone()),
                    });
                }
                // Чужой каталог: старый экземпляр доживает у своих пользователей.
                Some(_) => *guard = None,
                None => {}
            }
        }
        let min_free = config::reranker_required_free_mb();
        let enough_ram = from_env
            || crate::sysmem::available_bytes()
                .is_none_or(|bytes| bytes / (1024 * 1024) >= min_free);
        if enough_ram {
            match mr_ml::onnx::BgeReranker::load(&dir) {
                Ok(reranker) => {
                    let shared = std::sync::Arc::new(std::sync::Mutex::new(reranker));
                    *cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(CachedReranker {
                        dir,
                        reranker: shared.clone(),
                    });
                    return Box::new(OrtPairScorer {
                        reranker: Some(shared),
                    });
                }
                Err(err) => {
                    log::warn!("Реранкер итогов недоступен: {err}");
                }
            }
        } else {
            log::info!("Реранкер итогов пропущен из-за нехватки свободной памяти");
        }
    }
    Box::new(NoReranker)
}

fn repair_request(
    req: &GenerateRequest,
    thin: bool,
    decision_missed: bool,
    language: text::Language,
) -> GenerateRequest {
    let mut retry = request_seed(req, 43);
    let en = language == text::Language::En;
    if thin {
        retry.prompt.push_str(if en {
            "\n\nPrevious output was too short. Return at least two substantive items if the source contains facts; do not invent facts."
        } else {
            "\n\nПредыдущий ответ был слишком коротким. Верни минимум два содержательных пункта, если в источнике есть факты; не добавляй факты."
        });
    }
    if decision_missed {
        retry.prompt.push_str(if en {
            "\n\nThe source contains an explicit decision. Fill the decisions section with the adopted decision and supporting turn IDs."
        } else {
            "\n\nВ источнике есть явное решение. Заполни секцию решений, если есть явно принятое решение. Приведи его дословно и укажи номера опорных реплик."
        });
    }
    retry
}

fn effective_max_tokens(detail: Detail, chars: usize) -> u32 {
    let base = detail.max_tokens();
    match detail {
        Detail::Short => base,
        Detail::Normal if chars >= 6_000 => base.max(1536),
        Detail::Long if chars >= 6_000 => base.max(2304),
        _ => base,
    }
}

fn request(
    info: &BackendInfo,
    prompt: mr_summarize::prompt::Prompt,
    max_tokens: u32,
    grammar: Option<String>,
) -> PromptRequest {
    PromptRequest {
        req: GenerateRequest {
            model_path: super::model_path().unwrap_or_default(),
            system: prompt.system,
            prompt: prompt.user,
            max_tokens,
            temperature: 0.2,
            top_p: 0.9,
            repeat_penalty: 1.05,
            // На длинных многочанковых встречах presence_penalty > 0 вытесняет конкретные
            // имена и термины в пользу общих фраз и провоцирует смысловые подмены.
            presence_penalty: None,
            seed: 42,
            n_ctx: info.n_ctx,
            threads: info.threads,
            stop: vec!["<|im_end|>".to_string(), "<|endoftext|>".to_string()],
            grammar,
        },
        nonce: prompt.nonce,
    }
}

fn request_seed(req: &GenerateRequest, seed: u64) -> GenerateRequest {
    let mut retry = req.clone();
    retry.seed = seed;
    retry
}

#[cfg(test)]
mod tests;
