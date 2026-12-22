use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use mr_summarize::qa::{
    build_qa_plan, extract_citations, max_context_chars, needs_retrieval, strip_citation_markers,
    QaMessage,
};
use mr_summarize::{NoReranker, PairScorer, Transcript};
use serde_json::{json, Value};

use super::backend::{BackendError, CancelToken, GenerateRequest, SummaryBackend};
use super::catalog::{model_path, verified_model_sha};
use super::config;
use super::job::job_cell;
use super::memory;
use super::pipeline::build_pair_scorer;
use super::runner::open_backend;
use super::sidecar;
use super::store;
use super::{runtime_ready, ApiError};

static QA_RUNNING: AtomicBool = AtomicBool::new(false);
static QA_CANCEL: Mutex<Option<CancelToken>> = Mutex::new(None);

pub struct QaInput {
    pub file: String,
    pub question: String,
    pub history: Vec<QaMessage>,
}

pub enum QaEvent {
    Stage {
        phase: &'static str,
        pct: Option<u8>,
        label: String,
    },
    Meta {
        mode: &'static str,
        turns: usize,
    },
    Delta(String),
    Done {
        text: String,
        citations: Vec<usize>,
    },
    Error {
        code: &'static str,
        error: String,
    },
}

impl QaEvent {
    pub fn to_sse(&self) -> String {
        let (event, payload): (&str, Value) = match self {
            Self::Stage { phase, pct, label } => (
                "stage",
                json!({ "phase": phase, "pct": pct, "label": label }),
            ),
            Self::Meta { mode, turns } => {
                ("meta", json!({ "mode": mode, "turns_considered": turns }))
            }
            Self::Delta(text) => ("delta", json!({ "text": text })),
            Self::Done { text, citations } => {
                ("done", json!({ "text": text, "citations": citations }))
            }
            Self::Error { code, error } => ("error", json!({ "code": code, "error": error })),
        };
        format!("event: {event}\ndata: {payload}\n\n")
    }
}

pub fn is_active() -> bool {
    QA_RUNNING.load(Ordering::SeqCst)
}

pub fn cancel() -> bool {
    let token = QA_CANCEL.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(cancel) = token {
        cancel.cancel();
        sidecar::kill_current();
        true
    } else {
        false
    }
}

pub(super) struct QaSlotGuard;

impl Drop for QaSlotGuard {
    fn drop(&mut self) {
        *QA_CANCEL.lock().unwrap_or_else(|e| e.into_inner()) = None;
        QA_RUNNING.store(false, Ordering::SeqCst);
        sidecar::arm_idle_monitor();
    }
}

pub(super) fn acquire_qa_slot(recording: bool) -> Result<(CancelToken, QaSlotGuard), ApiError> {
    super::ensure_enabled()?;
    if recording {
        return Err(ApiError::new(
            409,
            "recording_active",
            "Идёт запись. Диалог доступен после её окончания.",
        ));
    }
    if super::transcription_pending() {
        return Err(ApiError::new(
            409,
            "transcription_running",
            "Идёт расшифровка. Диалог доступен после её окончания.",
        ));
    }
    if super::gpu::is_installing() {
        return Err(ApiError::new(
            409,
            "gpu_installing",
            "Устанавливается ускорение GPU. Дождитесь окончания.",
        ));
    }
    let guard = {
        let _slot = super::GENERATOR_SLOT
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let job = job_cell();
        if job.is_some() {
            return Err(ApiError::new(
                409,
                "busy_summary",
                "Сейчас собираются итоги. Дождитесь завершения.",
            ));
        }
        if QA_RUNNING.swap(true, Ordering::SeqCst) {
            return Err(ApiError::new(
                409,
                "busy_qa",
                "Уже формируется ответ. Дождитесь завершения или остановите его.",
            ));
        }
        if super::gpu::is_installing() {
            QA_RUNNING.store(false, Ordering::SeqCst);
            return Err(ApiError::new(
                409,
                "gpu_installing",
                "Устанавливается ускорение GPU. Дождитесь окончания.",
            ));
        }
        QaSlotGuard
    };
    let cancel = CancelToken::new();
    *QA_CANCEL.lock().unwrap_or_else(|e| e.into_inner()) = Some(cancel.clone());
    Ok((cancel, guard))
}

pub(super) fn resolve_qa_model() -> Result<(std::path::PathBuf, String, u32), ApiError> {
    let fake = super::backend::fake_mode().is_some();
    if fake {
        return Ok((
            std::path::PathBuf::new(),
            config::model_sha256().to_string(),
            memory::threads(memory::logical_cores()),
        ));
    }
    if !runtime_ready() {
        return Err(ApiError::new(
            503,
            "runtime_missing",
            "Диалог недоступен: локальный движок не найден.",
        ));
    }
    let Some(path) = model_path() else {
        return Err(ApiError::new(
            503,
            "model_missing",
            "Модель итогов не скачана.",
        ));
    };
    let Some(model_sha) = verified_model_sha(&path) else {
        return Err(ApiError::new(
            503,
            "model_missing",
            "Модель итогов не читается. Скачайте её заново.",
        ));
    };
    let allow_custom = std::env::var_os("MR_SUMMARY_ALLOW_CUSTOM").is_some_and(|v| v == "1")
        && (std::env::var_os("MR_SUMMARY_MODEL").is_some()
            || std::env::var_os("PODTEKST_SUMMARY_MODEL").is_some());
    if !allow_custom && model_sha != config::model_sha256() {
        return Err(ApiError::new(
            422,
            "model_corrupt",
            "Модель итогов повреждена. Скачайте её заново.",
        ));
    }
    let sidecar_loaded = sidecar::loaded_model_sha().as_deref() == Some(model_sha.as_str());
    let mem = memory::precheck(sidecar_loaded)
        .map_err(|error| ApiError::new(422, "low_memory", &error.user_message()))?;
    Ok((path, model_sha, mem.threads))
}

pub struct PreparedQa {
    transcript: Transcript,
    question: String,
    history: Vec<QaMessage>,
    model_path: std::path::PathBuf,
    model_sha: String,
    threads: u32,
    cancel: CancelToken,
    _guard: QaSlotGuard,
}

/// Валидация и захват слота до отправки HTTP 200 SSE-заголовков,
/// чтобы ошибки preflight (400/409/422/503) уходили обычным JSON.
pub fn prepare(input: QaInput, recording: bool) -> Result<PreparedQa, ApiError> {
    super::ensure_enabled()?;
    if input.question.trim().is_empty() {
        return Err(ApiError::new(400, "empty_question", "Введите вопрос."));
    }
    let (cancel, guard) = acquire_qa_slot(recording)?;

    let paths = store::resolve(&input.file).map_err(ApiError::store)?;
    let raw = std::fs::read_to_string(&paths.transcript)
        .map_err(|_| ApiError::store(store::StoreError::NoTranscript))?;
    let transcript =
        Transcript::from_json(&raw).map_err(|_| ApiError::store(store::StoreError::NoText))?;
    if transcript
        .utterances
        .iter()
        .all(|u| u.text.trim().is_empty())
    {
        return Err(ApiError::store(store::StoreError::NoText));
    }

    let (path, model_sha, threads) = resolve_qa_model()?;

    Ok(PreparedQa {
        transcript,
        question: input.question,
        history: input.history,
        model_path: path,
        model_sha,
        threads,
        cancel,
        _guard: guard,
    })
}

pub(super) enum QaBackend {
    Sidecar(Box<sidecar::SidecarBackend>),
    #[cfg(any(debug_assertions, test))]
    Fake(&'static str),
}

impl QaBackend {
    pub(super) fn open(model_sha: String, threads: u32) -> Result<Self, String> {
        #[cfg(any(debug_assertions, test))]
        if let Some(mode) = super::backend::fake_mode() {
            return Ok(Self::Fake(mode));
        }
        open_backend(model_sha, threads).map(|b| Self::Sidecar(Box::new(b)))
    }

    pub(super) fn is_fake(&self) -> bool {
        #[cfg(any(debug_assertions, test))]
        if matches!(self, Self::Fake(_)) {
            return true;
        }
        false
    }

    pub(super) fn effective_n_ctx(&self, requested: u32) -> u32 {
        match self {
            Self::Sidecar(b) => b.effective_n_ctx(requested),
            #[cfg(any(debug_assertions, test))]
            Self::Fake(_) => requested,
        }
    }

    pub(super) fn generate_streaming(
        &mut self,
        req: &GenerateRequest,
        cancel: &CancelToken,
        on_prefill: &mut dyn FnMut(u64, u64),
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String, BackendError> {
        match self {
            Self::Sidecar(b) => b.generate_streaming(req, cancel, on_prefill, on_delta),
            #[cfg(any(debug_assertions, test))]
            Self::Fake(mode) => fake_generate_streaming(mode, req, cancel, on_prefill, on_delta),
        }
    }

    pub(super) fn shutdown(&mut self) {
        match self {
            Self::Sidecar(b) => b.shutdown(),
            #[cfg(any(debug_assertions, test))]
            Self::Fake(_) => {}
        }
    }
}

#[cfg(any(debug_assertions, test))]
fn fake_generate_streaming(
    mode: &'static str,
    req: &GenerateRequest,
    cancel: &CancelToken,
    on_prefill: &mut dyn FnMut(u64, u64),
    on_delta: &mut dyn FnMut(&str),
) -> Result<String, BackendError> {
    if mode == "model_load" {
        return Err(BackendError::Load("fake load failure".to_string()));
    }
    on_prefill(50, 100);
    if mode == "gate" {
        if let Some(path) = std::env::var_os("MR_SUMMARY_FAKE_GATE") {
            let path = std::path::Path::new(&path);
            while !path.exists() {
                cancel.check()?;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    } else if mode == "slow" {
        for _ in 0..100 {
            cancel.check()?;
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    cancel.check()?;
    on_prefill(100, 100);
    let is_kb = req.prompt.contains("[#1 | ") && !req.prompt.contains("[#0 | ");
    let chunks: &[&str] = if is_kb {
        &[
            "По архиву встреч согласованы шаги [#1].\n",
            "Опорные реплики: [#1]",
        ]
    } else {
        &[
            "По итогам встречи согласованы шаги [#0]. ",
            "Подробности уточнены отдельно [#1].\n",
            "Опорные реплики: [#0, #1]",
        ]
    };
    let mut out = String::new();
    for chunk in chunks {
        cancel.check()?;
        on_delta(chunk);
        out.push_str(chunk);
    }
    Ok(out)
}

pub fn stream(prepared: PreparedQa, emit: impl FnMut(QaEvent) -> bool) {
    let emit_cell = std::cell::RefCell::new(emit);
    let send = |ev: QaEvent| (emit_cell.borrow_mut())(ev);

    let mut backend = match QaBackend::open(prepared.model_sha.clone(), prepared.threads) {
        Ok(b) => b,
        Err(msg) => {
            let _ = send(QaEvent::Error {
                code: "runtime_missing",
                error: msg,
            });
            return;
        }
    };
    let n_ctx = backend.effective_n_ctx(config::context_tokens());
    let max_chars = max_context_chars(n_ctx);

    let need_retrieve = needs_retrieval(&prepared.transcript, max_chars);
    if need_retrieve
        && !send(QaEvent::Stage {
            phase: "retrieve",
            pct: None,
            label: "Ищу релевантные фрагменты…".to_string(),
        })
    {
        prepared.cancel.cancel();
        return;
    }

    let mut scorer: Box<dyn PairScorer> = if need_retrieve && !backend.is_fake() {
        build_pair_scorer("sidecar")
    } else {
        Box::new(NoReranker)
    };

    let plan = build_qa_plan(
        &prepared.transcript,
        &prepared.question,
        &prepared.history,
        max_chars,
        scorer.as_mut(),
    );
    // Освобождаем реранкер до инференса LLM (вернётся в кэш через Drop).
    drop(scorer);

    if !send(QaEvent::Meta {
        mode: plan.mode.as_str(),
        turns: plan.turns_considered,
    }) {
        prepared.cancel.cancel();
        return;
    }

    let sidecar_loaded =
        sidecar::loaded_model_sha().as_deref() == Some(prepared.model_sha.as_str());
    let init_stage = if sidecar_loaded {
        QaEvent::Stage {
            phase: "prefill",
            pct: Some(5),
            label: "Читаю контекст встречи…".to_string(),
        }
    } else {
        QaEvent::Stage {
            phase: "load",
            pct: None,
            label: "Загружаю локальную модель…".to_string(),
        }
    };
    if !send(init_stage) {
        prepared.cancel.cancel();
        return;
    }

    let req = GenerateRequest {
        model_path: prepared.model_path,
        system: plan.system,
        prompt: plan.prompt,
        max_tokens: 512,
        temperature: 0.2,
        top_p: 0.9,
        repeat_penalty: 1.08,
        presence_penalty: None,
        seed: 42,
        n_ctx,
        threads: prepared.threads,
        stop: vec!["<|im_end|>".to_string(), "<end_of_turn>".to_string()],
        grammar: None,
    };

    let cancel_prefill = prepared.cancel.clone();
    let mut last_pct: u8 = 0;
    let mut on_prefill = |processed: u64, total: u64| {
        if cancel_prefill.is_cancelled() {
            return;
        }
        let pct = ((processed.saturating_mul(100)) / total.max(1)).min(99) as u8;
        if pct > last_pct {
            last_pct = pct;
            if !send(QaEvent::Stage {
                phase: "prefill",
                pct: Some(pct),
                label: format!("Читаю контекст… {pct}%"),
            }) {
                cancel_prefill.cancel();
            }
        }
    };

    let cancel = prepared.cancel.clone();
    let mut in_think = false;
    let mut think_buf = String::new();
    let mut on_delta = |chunk: &str| {
        if cancel.is_cancelled() {
            return;
        }
        // Страховка на случай, если модель начнёт вывод с <think>...</think>.
        if !in_think && think_buf.is_empty() && chunk.contains("<think>") {
            in_think = true;
        }
        if in_think {
            think_buf.push_str(chunk);
            if let Some((_, rest)) = think_buf.split_once("</think>") {
                let tail = rest.trim_start().to_string();
                in_think = false;
                think_buf.clear();
                if !tail.is_empty() && !send(QaEvent::Delta(tail)) {
                    cancel.cancel();
                }
            }
            return;
        }
        if !send(QaEvent::Delta(chunk.to_string())) {
            cancel.cancel();
        }
    };

    match backend.generate_streaming(&req, &prepared.cancel, &mut on_prefill, &mut on_delta) {
        Ok(text) => {
            let citations = extract_citations(&text, prepared.transcript.utterances.len());
            let clean = strip_citation_markers(&text);
            let _ = send(QaEvent::Done {
                text: clean,
                citations,
            });
        }
        Err(BackendError::Cancelled) => {
            sidecar::kill_current();
            let _ = send(QaEvent::Error {
                code: "cancelled",
                error: "Генерация остановлена.".to_string(),
            });
        }
        Err(BackendError::Oom) => {
            let _ = send(QaEvent::Error {
                code: "low_memory",
                error: "Не хватило памяти для ответа модели.".to_string(),
            });
        }
        Err(err) => {
            let _ = send(QaEvent::Error {
                code: "model_error",
                error: format!("Не удалось получить ответ модели ({err:?})."),
            });
        }
    }
    backend.shutdown();
}
