use std::time::Instant;

use mr_summarize::artifact::{
    ArtifactClassification, Generator, PresetInfo, Provenance, SourceInfo, SummaryArtifact,
    SummaryBody, Timings, Warning,
};
use mr_summarize::{
    classify, parse, preset, prompt, text, ClaimVerifier, Detail, NoReranker, PairScorer,
    SummaryError, Transcript, VerifyCandidate, VerifyVerdict,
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
    let source = std::fs::read_to_string(&spec.paths.transcript)
        .map_err(|_| super::SummaryJobError::NoTranscript)?;
    let transcript = Transcript::from_json(&source).map_err(|_| super::SummaryJobError::NoText)?;
    let check = classify::validate_source(&transcript).map_err(|e| match e {
        SummaryError::TooShort { .. } => super::SummaryJobError::TooShort,
        _ => super::SummaryJobError::NoText,
    })?;
    let preset_owned = super::catalog::resolve_preset(&spec.preset_id)
        .ok_or(super::SummaryJobError::InvalidPreset)?;
    let preset = &preset_owned;
    let rev = mr_summarize::artifact::source_rev(&transcript.utterances);
    let language = mr_summarize::text::language_of(&transcript.full_text());
    let output_language = if language == text::Language::En {
        text::Language::En
    } else {
        text::Language::Ru
    };
    let classification = classify::classify(&transcript);
    let info = backend.probe().map_err(map_backend)?;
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
    if check.short {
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
    let mut ctx = GenCtx {
        info: &info,
        detail: spec.detail,
        max_tokens,
        cancel,
        on_event: &mut *on_event,
        retry: &mut retry,
        language,
    };
    let plan = budget::plan(backend, preset, &transcript, chars, &ctx)?;
    let prepare_load_ms = backend.last_load_ms();
    let prepare_ms = (prepare_started.elapsed().as_millis() as u64).saturating_sub(prepare_load_ms);
    let generate_started = Instant::now();
    let single = matches!(&plan, budget::Plan::Single(_));
    let (parsed, last_request) = match plan {
        budget::Plan::Single(prompt) => {
            let generated = generate_with_retry(backend, prompt, preset, &mut ctx)?;
            (generated.parsed, Some(generated.prompt))
        }
        budget::Plan::Map(plan) => {
            coverage = plan.coverage;
            truncated = coverage < 1.0;
            chunk_count = plan.requests.len();
            reduce_levels = 1;
            let parsed = structured_map::run_structured_map(
                backend,
                preset,
                &transcript,
                plan,
                output_language,
                &mut ctx,
                &mut warnings,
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
    let mut scorer = build_pair_scorer(&info.runtime);
    let mut grounded = {
        let mut verifier = BackendClaimVerifier {
            backend,
            info: &info,
            cancel,
            on_event: &mut *ctx.on_event,
        };
        mr_summarize::grounding::ground_with_verifier(
            &parsed,
            &transcript,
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
        && mr_summarize::grounding::has_decision_cue(&transcript);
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
    // В map_reduce последний запрос — нарративный reduce без стенограммы; повторный
    // прогон по decision_missed имеет смысл только в single-pass, когда модель сама их пропустила.
    let decision_missed =
        single && decision_cue && decisions_empty(&grounded) && !parsed_had_decisions;
    if let Some(last_request) = last_request.filter(|_| thin || decision_missed) {
        let repair = repair_request(&last_request.req, thin, decision_missed, single);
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
                match parse::parse(&out, preset) {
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
                            };
                            mr_summarize::grounding::ground_with_verifier(
                                &parsed2,
                                &transcript,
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

    let total_ms = started.elapsed().as_millis() as u64;
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut artifact = SummaryArtifact {
        schema: mr_summarize::artifact::SCHEMA.to_string(),
        schema_minor: mr_summarize::artifact::SCHEMA_MINOR,
        id: super::id::new_job_id(),
        generated_at: now.clone(),
        source: SourceInfo {
            schema: 1,
            rev,
            utterances: transcript.non_empty_texts().count(),
            chars,
            language,
            duration_sec: duration(&transcript),
        },
        classification: ArtifactClassification::from_classification(
            &classification,
            now,
            classification.preset_id.as_deref() != Some(spec.preset_id.as_str()),
        ),
        preset: PresetInfo::from_preset(preset, spec.confirmed_sensitive, output_language),
        detail: spec.detail,
        output_language,
        generator: Generator {
            runtime: info.runtime.clone(),
            runtime_commit: if info.runtime == "fake" {
                "fake".to_string()
            } else {
                RUNTIME_COMMIT.to_string()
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
            context: info.n_ctx,
            threads: info.threads,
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
    #[cfg_attr(not(test), allow(dead_code))]
    raw: String,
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

fn generate_with_retry(
    backend: &mut dyn SummaryBackend,
    prompt_request: PromptRequest,
    preset: &preset::Preset,
    ctx: &mut GenCtx<'_>,
) -> Result<Generated, super::SummaryJobError> {
    let (out, injected) = screen_output(
        backend
            .generate(&prompt_request.req, ctx.cancel, ctx.on_event)
            .map_err(map_backend)?,
        &prompt_request.nonce,
    );
    // Плоский ответ с пунктами parser восстанавливает сам; repair нужен
    // только когда пунктов нет (иначе лишний вызов 60–140 с).
    match parse::parse(&out, preset) {
        Ok(mut parsed) => {
            if injected {
                mark_injection(&mut parsed);
            }
            Ok(Generated {
                raw: out,
                parsed,
                prompt: prompt_request,
            })
        }
        Err(_) => {
            let repair_prompt = prompt::build_repair(preset, ctx.language, &out);
            let grammar = prompt::markdown_grammar(
                preset,
                ctx.language,
                prompt::ReduceScope::AllSections,
                prompt::CitationMode::Optional,
            );
            let mut repair = request(ctx.info, repair_prompt, ctx.max_tokens, Some(grammar));
            repair.req.seed = 43;
            if !budget::fits(backend, &repair.req, ctx.cancel, budget::REPAIR_RESERVE)? {
                return Err(super::SummaryJobError::InvalidOutput);
            }
            ctx.retry.retries += 1;
            ctx.retry.reason = Some("invalid_output".to_string());
            let (repaired, injected) = screen_output(
                backend
                    .generate(&repair.req, ctx.cancel, ctx.on_event)
                    .map_err(map_backend)?,
                &repair.nonce,
            );
            let mut parsed = parse::parse(&repaired, preset)
                .map_err(|_| super::SummaryJobError::InvalidOutput)?;
            if injected {
                mark_injection(&mut parsed);
            }
            Ok(Generated {
                raw: repaired,
                parsed,
                prompt: repair,
            })
        }
    }
}

struct BackendClaimVerifier<'a> {
    backend: &'a mut dyn SummaryBackend,
    info: &'a BackendInfo,
    cancel: &'a CancelToken,
    on_event: &'a mut dyn FnMut(BackendEvent),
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
        let verify_prompt =
            prompt::build_verify(preset, &transcript.utterances, candidates, language);
        let grammar = if candidates.len() == 1 {
            prompt::verify_grammar(candidates[0].kind)
        } else {
            prompt::VERIFY_GRAMMAR.to_owned()
        };
        let mut req = request(self.info, verify_prompt, 256, Some(grammar));
        req.req.temperature = 0.0;
        req.req.top_p = 1.0;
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
}

#[cfg(feature = "onnx")]
struct OrtPairScorer(mr_ml::onnx::BgeReranker);

#[cfg(feature = "onnx")]
impl PairScorer for OrtPairScorer {
    fn score_pairs(&mut self, pairs: &[(&str, &str)]) -> Result<Vec<f32>, String> {
        self.0.score_pairs(pairs)
    }
}

fn build_pair_scorer(runtime: &str) -> Box<dyn PairScorer> {
    if runtime == "fake" {
        return Box::new(NoReranker);
    }
    #[cfg(feature = "onnx")]
    if let Some((dir, from_env)) = super::catalog::reranker_dir() {
        let min_free = config::reranker_required_free_mb();
        let enough_ram = from_env
            || crate::sysmem::available_bytes()
                .is_none_or(|bytes| bytes / (1024 * 1024) >= min_free);
        if enough_ram {
            match mr_ml::onnx::BgeReranker::load(&dir) {
                Ok(reranker) => return Box::new(OrtPairScorer(reranker)),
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
    single: bool,
) -> GenerateRequest {
    let mut retry = request_seed(req, 43);
    if thin {
        retry.prompt.push_str(
            "\n\nПредыдущий ответ был слишком коротким. Верни минимум два содержательных пункта, если в источнике есть факты; не добавляй факты.",
        );
    }
    if decision_missed {
        if single {
            retry.prompt.push_str(
                "\n\nВ источнике есть явное решение. Заполни секцию решений, если есть явно принятое решение. Приведи его дословно и укажи номера опорных реплик.",
            );
        } else {
            retry.prompt.push_str(
                "\n\nВ исходной встрече было явное решение. Если оно есть в частичных протоколах, обязательно заполни секцию решений дословным решением из них или не выводи её.",
            );
        }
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

fn duration(transcript: &Transcript) -> f64 {
    let end = transcript.utterances.iter().map(|u| u.end).reduce(f64::max);
    let start = transcript
        .utterances
        .iter()
        .map(|u| u.start)
        .reduce(f64::min);
    match (end, start) {
        (Some(end), Some(start)) => (end - start).max(0.0),
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_flat_output_is_recovered_without_repair() {
        let dir = std::env::temp_dir().join(format!(
            "mr-pipeline-flat-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let utterances = vec![
            serde_json::json!({"start":0.0,"end":1.0,"speaker":"Анна","text":"Решили перенести запуск."}),
            serde_json::json!({"start":1.0,"end":2.0,"speaker":"Борис","text":"Борис доделает отчёт до среды."}),
            serde_json::json!({"start":2.0,"end":3.0,"speaker":"Анна","text":"Что осталось по бюджету?"}),
        ];
        let paths = super::super::store::summary_paths(&dir, "flat", "flat.wav".into());
        std::fs::write(
            &paths.transcript,
            serde_json::to_vec(&serde_json::json!({"utterances": utterances})).unwrap(),
        )
        .unwrap();
        let spec = JobSpec {
            paths,
            preset_id: "meeting".to_string(),
            detail: Detail::Normal,
            confirmed_sensitive: false,
            allow_downgrade: false,
            force: false,
            model_sha: config::model_sha256().to_string(),
        };
        let mut backend = super::super::fake::FakeBackend::new("flat_once");
        let cancel = CancelToken::new();
        let mut on_event = |_event: BackendEvent| {};
        let output = super::run(&spec, &mut backend, &cancel, &mut on_event)
            .expect("flat parser должен дать артефакт без repair");
        assert_eq!(
            backend.calls(),
            1,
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
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fake_meeting_above_10k_routes_to_bounded_map_reduce() {
        let dir = std::env::temp_dir().join(format!(
            "mr-pipeline-single-large-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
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
        let transcript = serde_json::json!({"utterances": utterances});
        let paths = super::super::store::summary_paths(&dir, "long", "long.wav".into());
        std::fs::write(&paths.transcript, serde_json::to_vec(&transcript).unwrap()).unwrap();
        let spec = JobSpec {
            paths,
            preset_id: "meeting".to_string(),
            detail: Detail::Normal,
            confirmed_sensitive: false,
            allow_downgrade: false,
            force: false,
            model_sha: config::model_sha256().to_string(),
        };
        let mut backend = super::super::fake::FakeBackend::new("ok");
        let cancel = CancelToken::new();
        let mut on_event = |_event: BackendEvent| {};
        let output = super::run(&spec, &mut backend, &cancel, &mut on_event)
            .expect("map_reduce для 50k символов должен завершиться");
        assert_eq!(output.artifact.provenance.mode, "map_reduce");
        assert!(output.artifact.provenance.chunks >= 2);
        assert_eq!(output.artifact.provenance.reduce_levels, 1);
        assert_eq!(output.artifact.summary.coverage, 1.0);
        assert_eq!(backend.calls(), output.artifact.provenance.chunks + 2);
        assert!(!output.artifact.summary.sections.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fake_oversized_source_uses_reduce_and_grounds() {
        let dir = std::env::temp_dir().join(format!(
            "mr-pipeline-reduce-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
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
        let transcript = serde_json::json!({"utterances": utterances});
        let paths = super::super::store::summary_paths(&dir, "long", "long.wav".into());
        std::fs::write(&paths.transcript, serde_json::to_vec(&transcript).unwrap()).unwrap();
        let spec = JobSpec {
            paths,
            preset_id: "meeting".to_string(),
            detail: Detail::Normal,
            confirmed_sensitive: false,
            allow_downgrade: false,
            force: false,
            model_sha: config::model_sha256().to_string(),
        };
        let mut backend = super::super::fake::FakeBackend::new("ok");
        let cancel = CancelToken::new();
        let mut on_event = |_event: BackendEvent| {};
        let output = super::run(&spec, &mut backend, &cancel, &mut on_event)
            .expect("fake map-reduce должен завершиться");
        assert_eq!(output.artifact.provenance.mode, "map_reduce");
        assert_eq!(output.artifact.provenance.reduce_levels, 1);
        assert!(output.artifact.provenance.chunks >= 2);
        assert_eq!(output.artifact.summary.coverage, 1.0);
        assert_eq!(backend.calls(), output.artifact.provenance.chunks + 2);
        assert!(!output.artifact.summary.sections.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn english_fixture_keeps_titles_deadline_and_locale() {
        let dir = std::env::temp_dir().join(format!(
            "mr-pipeline-en-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let utterances = vec![
            serde_json::json!({"start":0.0,"end":1.0,"speaker":"Ann","text":"We decided to move the launch to next week."}),
            serde_json::json!({"start":1.0,"end":2.0,"speaker":"Bob","text":"Bob will update the report by Friday."}),
            serde_json::json!({"start":2.0,"end":3.0,"speaker":"Ann","text":"Who checks the budget?"}),
        ];
        let paths = super::super::store::summary_paths(&dir, "en", "en.wav".into());
        std::fs::write(
            &paths.transcript,
            serde_json::to_vec(&serde_json::json!({"utterances": utterances})).unwrap(),
        )
        .unwrap();
        let spec = JobSpec {
            paths,
            preset_id: "meeting".to_string(),
            detail: Detail::Normal,
            confirmed_sensitive: false,
            allow_downgrade: false,
            force: false,
            model_sha: config::model_sha256().to_string(),
        };
        let mut backend = super::super::fake::FakeBackend::new("ok");
        let cancel = CancelToken::new();
        let mut on_event = |_event: BackendEvent| {};
        let output = super::run(&spec, &mut backend, &cancel, &mut on_event)
            .expect("english fixture должен собраться");
        let artifact = output.artifact;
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
        assert!(markdown.contains("# Meeting summary"), "{markdown}");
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
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn echoed_nonce_is_dropped_and_flagged() {
        let dir = std::env::temp_dir().join(format!(
            "mr-pipeline-nonce-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let utterances = vec![
            serde_json::json!({"start":0.0,"end":1.0,"speaker":"Анна","text":"Нормальный пункт из источника."}),
            serde_json::json!({"start":1.0,"end":2.0,"speaker":"Борис","text":"Второй нормальный пункт."}),
        ];
        let paths = super::super::store::summary_paths(&dir, "nonce", "nonce.wav".into());
        std::fs::write(
            &paths.transcript,
            serde_json::to_vec(&serde_json::json!({"utterances": utterances})).unwrap(),
        )
        .unwrap();
        let spec = JobSpec {
            paths,
            preset_id: "meeting".to_string(),
            detail: Detail::Normal,
            confirmed_sensitive: false,
            allow_downgrade: false,
            force: false,
            model_sha: config::model_sha256().to_string(),
        };
        let mut backend = super::super::fake::FakeBackend::new("nonce_echo");
        let cancel = CancelToken::new();
        let mut on_event = |_event: BackendEvent| {};
        let output = super::run(&spec, &mut backend, &cancel, &mut on_event)
            .expect("nonce не должен ронять весь job");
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
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn map_chunk_injection_reaches_final_warnings() {
        let dir = std::env::temp_dir().join(format!(
            "mr-pipeline-map-inj-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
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
        let paths = super::super::store::summary_paths(&dir, "mapinj", "mapinj.wav".into());
        std::fs::write(
            &paths.transcript,
            serde_json::to_vec(&serde_json::json!({"utterances": utterances})).unwrap(),
        )
        .unwrap();
        let spec = JobSpec {
            paths,
            preset_id: "meeting".to_string(),
            detail: Detail::Normal,
            confirmed_sensitive: false,
            allow_downgrade: false,
            force: false,
            model_sha: config::model_sha256().to_string(),
        };
        let mut backend = super::super::fake::FakeBackend::new("map_injection");
        let cancel = CancelToken::new();
        let mut on_event = |_event: BackendEvent| {};
        let output = super::run(&spec, &mut backend, &cancel, &mut on_event)
            .expect("map injection не должен терять job");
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
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn model_load_failure_writes_no_artifact() {
        let dir = std::env::temp_dir().join(format!(
            "mr-pipeline-load-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let utterances = vec![
            serde_json::json!({"start":0.0,"end":1.0,"speaker":"Анна","text":"Решили перенести запуск."}),
            serde_json::json!({"start":1.0,"end":2.0,"speaker":"Борис","text":"Надо подготовить отчёт до среды."}),
        ];
        let paths = super::super::store::summary_paths(&dir, "load", "load.wav".into());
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
            force: false,
            model_sha: config::model_sha256().to_string(),
        };
        let mut backend = super::super::fake::FakeBackend::new("model_load");
        let cancel = CancelToken::new();
        let mut on_event = |_event: BackendEvent| {};
        let error = match super::run(&spec, &mut backend, &cancel, &mut on_event) {
            Ok(_) => panic!("model_load не вернул ошибку"),
            Err(error) => error,
        };
        assert_eq!(error, super::super::SummaryJobError::ModelLoad);
        assert!(!paths.json.exists(), "артефакт записан после model_load");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn structured_map_preserves_quarter_coverage_and_confidence() {
        let dir = std::env::temp_dir().join(format!(
            "mr-pipeline-q4-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let pad = "контекст ".repeat(24);
        let utterances: Vec<serde_json::Value> = (0..120)
            .map(|i| {
                let text = match i {
                    5 => format!("Анна: решили заморозить API до среды. {pad}"),
                    45 => {
                        format!("Борис: нужно обновить схему миграции, Борис сделает завтра. {pad}")
                    }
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
        let paths = super::super::store::summary_paths(&dir, "q4", "q4.wav".into());
        std::fs::write(
            &paths.transcript,
            serde_json::to_vec(&serde_json::json!({"utterances": utterances})).unwrap(),
        )
        .unwrap();
        let spec = JobSpec {
            paths,
            preset_id: "meeting".to_string(),
            detail: Detail::Normal,
            confirmed_sensitive: false,
            allow_downgrade: false,
            force: false,
            model_sha: config::model_sha256().to_string(),
        };
        let mut backend = super::super::fake::FakeBackend::new("ok");
        let cancel = CancelToken::new();
        let mut on_event = |_event: BackendEvent| {};
        let output = super::run(&spec, &mut backend, &cancel, &mut on_event)
            .expect("четырёхквартальный конвейер должен завершиться");
        assert_eq!(output.artifact.schema_minor, 2);
        assert_eq!(output.artifact.provenance.mode, "map_reduce");
        assert!(output.artifact.provenance.chunks >= 2);
        let has_confidence = output
            .artifact
            .summary
            .sections
            .iter()
            .flat_map(|s| &s.items)
            .all(|it| it.confidence.is_some());
        assert!(has_confidence);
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
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reduce_invalid_synthesis_falls_back_to_reconciled_events() {
        let dir = std::env::temp_dir().join(format!(
            "mr-pipeline-reduce-inv-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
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
        let paths = super::super::store::summary_paths(&dir, "long", "long.wav".into());
        std::fs::write(
            &paths.transcript,
            serde_json::to_vec(&serde_json::json!({"utterances": utterances})).unwrap(),
        )
        .unwrap();
        let spec = JobSpec {
            paths,
            preset_id: "meeting".to_string(),
            detail: Detail::Normal,
            confirmed_sensitive: false,
            allow_downgrade: false,
            force: true,
            model_sha: config::model_sha256().to_string(),
        };
        let mut backend = super::super::fake::FakeBackend::new("reduce_invalid");
        let cancel = CancelToken::new();
        let mut on_event = |_event: BackendEvent| {};
        let output = super::run(&spec, &mut backend, &cancel, &mut on_event)
            .expect("сбой синтеза должен переходить на резерв из событий");
        assert_eq!(output.artifact.provenance.mode, "map_reduce");
        assert_eq!(
            output.artifact.provenance.retry_reason.as_deref(),
            Some("reduce_invalid")
        );
        assert!(output.artifact.provenance.parser_recovered >= 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
