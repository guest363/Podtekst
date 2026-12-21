use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::backend::{
    BackendError, BackendEvent, BackendInfo, CancelToken, GenerateRequest, Phase, SummaryBackend,
};
use super::config;
use super::runtime_locator::RuntimeInfo;
use helpers::{
    api_key_path, build_args, build_strata_args, hide_window, map_ureq, new_token, parallel_slots,
    prepend_lib_path, reserve_port, sanitize_output, write_token, EngineKind, GpuArgs,
};

pub(super) mod helpers;

const IDLE_KILL: Duration = Duration::from_secs(120);
/// Холодная загрузка 2.4 ГБ на занятой машине не укладывается в 10 с;
/// 30 с — запас, после которого сломанный runtime уже не ждём.
const HEALTH_WAIT: Duration = Duration::from_secs(30);
/// Крупная 35B MoE модель в RustingStrata требует больше времени на mmap и GPU-инициализацию.
const STRATA_HEALTH_WAIT: Duration = Duration::from_secs(180);
/// Жёсткий потолок SSE: даже бесконечный поток не съест память.
const STREAM_CEILING: usize = 4 * 1024 * 1024;
/// Байт SSE на один токен с запасом на UTF-8 и служебный JSON.
const STREAM_BYTES_PER_TOKEN: usize = 512;
const STREAM_PREFILL_BYTES: usize = 64 * 1024;

struct TokenGuard(Option<PathBuf>);

impl TokenGuard {
    fn path(&self) -> &Path {
        self.0.as_deref().expect("token guard active")
    }

    fn disarm(mut self) -> Option<PathBuf> {
        self.0.take()
    }
}

impl Drop for TokenGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

struct SidecarState {
    child: Child,
    port: u16,
    engine: EngineKind,
    model_sha: String,
    gpu_layers: u32,
    gpu_device: Option<String>,
    gpu_backend: Option<PathBuf>,
    token: String,
    token_path: Option<PathBuf>,
}

static SIDECAR: OnceLock<Mutex<Option<SidecarState>>> = OnceLock::new();
static LAST_USED: OnceLock<Mutex<Instant>> = OnceLock::new();
static IDLE_ARMED: AtomicBool = AtomicBool::new(false);

fn sidecar_cell() -> &'static Mutex<Option<SidecarState>> {
    SIDECAR.get_or_init(|| Mutex::new(None))
}

fn last_used() -> &'static Mutex<Instant> {
    LAST_USED.get_or_init(|| Mutex::new(Instant::now()))
}

pub fn touch() {
    *last_used().lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
}

fn probe_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_millis(300))
            .timeout_read(Duration::from_millis(1000))
            .build()
    })
}

fn auth(token: &str) -> String {
    format!("Bearer {token}")
}

fn health_ok(port: u16, token: &str) -> bool {
    let Ok(response) = probe_agent()
        .get(&format!("http://127.0.0.1:{port}/health"))
        .set("Authorization", &auth(token))
        .call()
    else {
        return false;
    };
    if response.status() != 200 {
        return false;
    }
    let body = response.into_string().unwrap_or_default();
    !body.replace(' ', "").contains("\"unloaded\":true")
}

/// `/props` подтверждает, что на порту именно наш alias, файл модели и
/// контекст; одного 200 от чужого локального слушателя недостаточно.
fn props_ok(port: u16, token: &str, model_path: &Path, n_ctx: u32) -> bool {
    let Ok(response) = probe_agent()
        .get(&format!("http://127.0.0.1:{port}/props"))
        .set("Authorization", &auth(token))
        .call()
    else {
        return false;
    };
    let Ok(text) = response.into_string() else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    let expected_slots = u64::from(parallel_slots(n_ctx));
    value.get("model_alias").and_then(|v| v.as_str()) == Some(config::model_id())
        && value.get("total_slots").and_then(|v| v.as_u64()) == Some(expected_slots)
        && value
            .pointer("/default_generation_settings/n_ctx")
            .and_then(|v| v.as_u64())
            == Some(n_ctx as u64)
        && same_model_path(value.get("model_path").and_then(|v| v.as_str()), model_path)
}

fn same_model_path(reported: Option<&str>, expected: &Path) -> bool {
    let Some(reported) = reported else {
        return false;
    };
    let reported = Path::new(reported);
    match (reported.canonicalize(), expected.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => reported.file_name() == expected.file_name(),
    }
}

fn wait_health(
    child: &mut Child,
    port: u16,
    token: &str,
    timeout: Duration,
    cancel: &CancelToken,
) -> Result<(), BackendError> {
    let started = Instant::now();
    while started.elapsed() < timeout {
        cancel.check()?;
        if health_ok(port, token) {
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(BackendError::Load(format!(
                "exit {}",
                status.code().unwrap_or(-1)
            )));
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Err(BackendError::Load("health timeout".to_string()))
}

pub struct SidecarBackend {
    engine: EngineKind,
    runtime: RuntimeInfo,
    fallback: Option<RuntimeInfo>,
    model_sha: String,
    threads: u32,
    threads_batch: u32,
    gpu_layers: u32,
    gpu_device: Option<String>,
    gpu_backend: Option<PathBuf>,
    gpu_integrated: Option<bool>,
    /// Потолок контекста после аварийного переключения с GPU на CPU.
    ctx_cap: Option<u32>,
    load_ms: u64,
    last_truncated: bool,
    truncated_generations: usize,
    http_tokens: ureq::Agent,
    http_generate: ureq::Agent,
    probed: Option<(u16, PathBuf, u32)>,
}

impl SidecarBackend {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        runtime: &RuntimeInfo,
        model_sha: String,
        threads: u32,
        gpu_layers: u32,
        gpu_device: Option<String>,
        gpu_backend: Option<PathBuf>,
        gpu_integrated: Option<bool>,
        fallback: Option<RuntimeInfo>,
    ) -> Self {
        Self::new_with_engine(
            EngineKind::LlamaCpp,
            runtime,
            model_sha,
            threads,
            gpu_layers,
            gpu_device,
            gpu_backend,
            gpu_integrated,
            fallback,
        )
    }

    pub fn new_strata(
        runtime: &RuntimeInfo,
        model_sha: String,
        threads: u32,
        use_gpu: bool,
    ) -> Self {
        Self::new_with_engine(
            EngineKind::RustingStrata,
            runtime,
            model_sha,
            threads,
            if use_gpu { 99 } else { 0 },
            None,
            None,
            Some(false),
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_with_engine(
        engine: EngineKind,
        runtime: &RuntimeInfo,
        model_sha: String,
        threads: u32,
        gpu_layers: u32,
        gpu_device: Option<String>,
        gpu_backend: Option<PathBuf>,
        gpu_integrated: Option<bool>,
        fallback: Option<RuntimeInfo>,
    ) -> Self {
        Self {
            engine,
            runtime: runtime.clone(),
            fallback,
            model_sha,
            threads,
            threads_batch: super::memory::batch_threads(super::memory::logical_cores()),
            gpu_layers,
            gpu_device,
            gpu_backend,
            gpu_integrated,
            ctx_cap: None,
            load_ms: 0,
            last_truncated: false,
            truncated_generations: 0,
            http_tokens: ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(2))
                .timeout_read(Duration::from_secs(30))
                .build(),
            http_generate: ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(2))
                .timeout_read(Duration::from_secs(300))
                .build(),
            probed: None,
        }
    }

    fn effective_n_ctx(&self, requested: u32) -> u32 {
        self.ctx_cap
            .map_or(requested, |ceiling| requested.min(ceiling))
    }

    fn slots_for(&self, n_ctx: u32) -> usize {
        let eff = self.effective_n_ctx(n_ctx);
        match self.engine {
            EngineKind::RustingStrata => helpers::strata_parallel_slots(eff) as usize,
            EngineKind::LlamaCpp => helpers::parallel_slots(eff) as usize,
        }
    }

    fn ensure_context(
        &mut self,
        req: &GenerateRequest,
        cancel: &CancelToken,
    ) -> Result<(), BackendError> {
        let n_ctx = self.effective_n_ctx(req.n_ctx);
        let input_tokens = self.count_input_tokens(req, cancel)?;
        if u64::from(input_tokens) + u64::from(req.max_tokens) > u64::from(n_ctx) {
            Err(BackendError::Oom)
        } else {
            Ok(())
        }
    }

    fn switch_to_cpu(&mut self, requested_ctx: u32) {
        self.runtime = self.fallback.take().expect("fallback checked");
        self.gpu_layers = 0;
        self.gpu_device = None;
        self.gpu_backend = None;
        self.gpu_integrated = None;
        self.ctx_cap = Some(config::cpu_fallback_context_tokens(requested_ctx));
        self.probed = None;
        super::gpu::invalidate_runtime_cache();
    }

    fn ensure_loaded(
        &mut self,
        req: &GenerateRequest,
        cancel: &CancelToken,
    ) -> Result<(), BackendError> {
        match self.ensure_loaded_once(req, cancel) {
            Ok(()) => Ok(()),
            Err(error @ (BackendError::Load(_) | BackendError::Oom | BackendError::Crashed))
                if self.gpu_layers > 0 && self.fallback.is_some() =>
            {
                crate::note!("summary: GPU load failed, CPU fallback: {error:?}");
                self.switch_to_cpu(req.n_ctx);
                self.ensure_loaded_once(req, cancel)
            }
            Err(error) => Err(error),
        }
    }

    fn ensure_loaded_once(
        &mut self,
        req: &GenerateRequest,
        cancel: &CancelToken,
    ) -> Result<(), BackendError> {
        cancel.check()?;
        let n_ctx = self.effective_n_ctx(req.n_ctx);
        let mut cell = sidecar_cell().lock().unwrap_or_else(|e| e.into_inner());
        let reuse = match cell.as_mut() {
            Some(state) => {
                let alive = state.child.try_wait().ok().flatten().is_none();
                if !alive
                    || state.engine != self.engine
                    || state.model_sha != self.model_sha
                    || state.gpu_layers != self.gpu_layers
                    || state.gpu_device != self.gpu_device
                    || state.gpu_backend != self.gpu_backend
                {
                    false
                } else if self.probed.as_ref().is_some_and(|(p, m, c)| {
                    *p == state.port && *m == req.model_path && *c == n_ctx
                }) {
                    true
                } else if health_ok(state.port, &state.token)
                    && (self.engine == EngineKind::RustingStrata
                        || props_ok(state.port, &state.token, &req.model_path, n_ctx))
                {
                    self.probed = Some((state.port, req.model_path.clone(), n_ctx));
                    true
                } else {
                    false
                }
            }
            None => false,
        };
        if reuse {
            drop(cell);
            touch();
            return Ok(());
        }
        self.probed = None;
        kill_state(cell.take());
        drop(cell);
        let port_guard = reserve_port()?;
        let port = port_guard.port();
        let token = new_token();
        let token_guard = if self.engine == EngineKind::LlamaCpp {
            let token_path = api_key_path();
            write_token(&token_path, &token)?;
            TokenGuard(Some(token_path))
        } else {
            TokenGuard(None)
        };
        let args = match self.engine {
            EngineKind::LlamaCpp => build_args(
                &req.model_path,
                port,
                token_guard.path(),
                req.threads,
                self.threads_batch,
                n_ctx,
                GpuArgs {
                    layers: self.gpu_layers,
                    device: self.gpu_device.as_deref(),
                    integrated: self.gpu_integrated,
                },
            ),
            EngineKind::RustingStrata => {
                build_strata_args(&req.model_path, port, n_ctx, self.gpu_layers > 0)
            }
        };
        let mut cmd = Command::new(&self.runtime.exe);
        cmd.args(&args)
            .current_dir(&self.runtime.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if self.engine == EngineKind::LlamaCpp {
            prepend_lib_path(&mut cmd, &self.runtime.dir, self.gpu_backend.as_deref());
            if let Some(backend) = self.gpu_backend.as_deref() {
                cmd.env("GGML_BACKEND_PATH", backend);
            }
        } else {
            // Ключ через окружение: не попадает в argv и /proc/<pid>/cmdline.
            cmd.env("STRATA_API_KEY", &token)
                .env("STRATA_NO_UPDATE_CHECK", "1")
                .env("NO_COLOR", "1");
        }
        hide_window(&mut cmd);
        let load_started = Instant::now();
        port_guard.release();
        let mut child = cmd.spawn().map_err(|e| BackendError::Load(e.to_string()))?;
        let pid = child.id();
        let start = super::process::start_time(pid).unwrap_or_default();
        let record = super::process::PidRecord {
            pid,
            start_time: start,
        };
        let _ = super::process::write_record(&record);
        let health_wait = match self.engine {
            EngineKind::LlamaCpp => HEALTH_WAIT,
            EngineKind::RustingStrata => STRATA_HEALTH_WAIT,
        };
        if let Err(e) = wait_health(&mut child, port, &token, health_wait, cancel) {
            let _ = child.kill();
            let _ = child.wait();
            super::process::remove_record();
            return Err(e);
        }
        if self.engine == EngineKind::LlamaCpp && !props_ok(port, &token, &req.model_path, n_ctx) {
            let _ = child.kill();
            let _ = child.wait();
            super::process::remove_record();
            return Err(BackendError::Load("props mismatch".to_string()));
        }
        self.load_ms += load_started.elapsed().as_millis() as u64;
        if self.engine == EngineKind::LlamaCpp {
            if let Err(error) = super::memory::check_peak(pid, n_ctx) {
                let _ = child.kill();
                let _ = child.wait();
                super::process::remove_record();
                crate::note!("summary: post-load peak {} MiB", error_peak(&error));
                return Err(BackendError::Oom);
            }
        } else if let Some(peak) = crate::sysmem::peak_mb(pid) {
            crate::note!("summary: post-load peak {:.0} MiB", peak);
        }
        let mut cell = sidecar_cell().lock().unwrap_or_else(|e| e.into_inner());
        kill_state(cell.take());
        *cell = Some(SidecarState {
            child,
            port,
            engine: self.engine,
            model_sha: self.model_sha.clone(),
            gpu_layers: self.gpu_layers,
            gpu_device: self.gpu_device.clone(),
            gpu_backend: self.gpu_backend.clone(),
            token,
            token_path: token_guard.disarm(),
        });
        drop(cell);
        self.probed = Some((port, req.model_path.clone(), n_ctx));
        touch();
        Ok(())
    }

    fn connection(
        &mut self,
        req: &GenerateRequest,
        cancel: &CancelToken,
    ) -> Result<(u16, String), BackendError> {
        self.ensure_loaded(req, cancel)?;
        let cell = sidecar_cell().lock().unwrap_or_else(|e| e.into_inner());
        let state = cell.as_ref().ok_or(BackendError::Crashed)?;
        Ok((state.port, state.token.clone()))
    }

    fn run_generate(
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

    pub(super) fn generate_streaming(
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

    fn record_truncation(&mut self, truncated: bool) {
        self.last_truncated = truncated;
        if truncated {
            self.truncated_generations += 1;
            crate::note!("summary: completion truncated by max_tokens (finish_reason=length)");
        }
    }
}

fn send_completion(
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

fn stream_cap(max_tokens: u32) -> usize {
    (max_tokens as usize)
        .saturating_mul(STREAM_BYTES_PER_TOKEN)
        .saturating_add(STREAM_PREFILL_BYTES)
        .clamp(256 * 1024, STREAM_CEILING)
}

fn completion_body(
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
fn read_stream_with_meta<R: BufRead>(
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

fn error_peak(error: &super::memory::MemoryError) -> u64 {
    match error {
        super::memory::MemoryError::Peak { peak_mb } => *peak_mb,
        _ => 0,
    }
}

impl SummaryBackend for SidecarBackend {
    fn probe(&mut self) -> Result<BackendInfo, BackendError> {
        let runtime = match self.engine {
            EngineKind::RustingStrata => format!("rustingstrata/{}", self.runtime.version),
            EngineKind::LlamaCpp => {
                let suffix = if self.gpu_layers > 0 { "-gpu" } else { "" };
                format!("llama.cpp/{}{suffix}", self.runtime.version)
            }
        };
        Ok(BackendInfo {
            runtime,
            version: self.runtime.version.clone(),
            commit: self.runtime.commit.clone(),
            model_id: config::model_id().to_string(),
            n_ctx: self.effective_n_ctx(config::context_tokens()),
            threads: self.threads,
        })
    }

    fn count_input_tokens(
        &mut self,
        req: &GenerateRequest,
        cancel: &CancelToken,
    ) -> Result<u32, BackendError> {
        #[derive(serde::Deserialize)]
        struct TokenCount {
            input_tokens: u32,
        }

        let (port, token) = self.connection(req, cancel)?;
        if self.engine == EngineKind::RustingStrata {
            let content = format!("{}\n{}", req.system, req.prompt);
            let body = serde_json::json!({ "content": content, "add_special": true });
            if let Ok(response) = self
                .http_tokens
                .post(&format!("http://127.0.0.1:{port}/tokenize"))
                .set("Content-Type", "application/json")
                .set("Authorization", &auth(&token))
                .send_string(&body.to_string())
            {
                if let Ok(val) =
                    serde_json::from_reader::<_, serde_json::Value>(response.into_reader())
                {
                    if let Some(arr) = val.get("tokens").and_then(|v| v.as_array()) {
                        return Ok(arr.len() as u32 + 12);
                    }
                }
            }
            return Ok((content.chars().count() / 3) as u32 + 16);
        }
        let response = self
            .http_tokens
            .post(&format!(
                "http://127.0.0.1:{port}/v1/chat/completions/input_tokens"
            ))
            .set("Content-Type", "application/json")
            .set("Authorization", &auth(&token))
            .send_string(&completion_body(req, false, self.engine).to_string())
            .map_err(|e| {
                self.probed = None;
                map_ureq(e)
            })?;
        let count: TokenCount = serde_json::from_reader(response.into_reader().take(1024))
            .map_err(|_| BackendError::Http("invalid input token count".to_string()))?;
        Ok(count.input_tokens)
    }

    fn generate(
        &mut self,
        req: &GenerateRequest,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(BackendEvent),
    ) -> Result<String, BackendError> {
        match self.run_generate(req, cancel, on_event) {
            Ok(text) => Ok(text),
            Err(BackendError::Crashed) if self.gpu_layers > 0 && self.fallback.is_some() => {
                crate::note!("summary: GPU generation crashed, CPU retry");
                kill_current();
                self.switch_to_cpu(req.n_ctx);
                self.ensure_context(req, cancel)?;
                self.run_generate(req, cancel, on_event)
            }
            Err(error) => Err(error),
        }
    }

    fn parallel_slots(&self) -> usize {
        self.slots_for(config::context_tokens())
    }

    fn generate_batch(
        &mut self,
        reqs: &[GenerateRequest],
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(BackendEvent),
    ) -> Vec<Result<String, BackendError>> {
        if reqs.is_empty() {
            return Vec::new();
        }
        let slots = self.slots_for(reqs[0].n_ctx);
        if reqs.len() == 1 || slots <= 1 {
            return reqs
                .iter()
                .map(|req| self.generate(req, cancel, on_event))
                .collect();
        }
        let mut results: Vec<Result<String, BackendError>> = Vec::with_capacity(reqs.len());
        for wave in reqs.chunks(slots) {
            if let Err(err) = cancel.check() {
                results.extend(wave.iter().map(|_| Err(err.clone())));
                continue;
            }
            let (port, token) = match self.connection(&reqs[0], cancel) {
                Ok(conn) => conn,
                Err(err) => {
                    results.extend(wave.iter().map(|_| Err(err.clone())));
                    continue;
                }
            };
            let agent = &self.http_generate;
            let token_ref = token.as_str();
            let engine = self.engine;
            let wave_res: Vec<Result<(String, bool), BackendError>> = std::thread::scope(|scope| {
                let (tx, rx) = std::sync::mpsc::channel::<BackendEvent>();
                let handles: Vec<_> = wave
                    .iter()
                    .map(|req| {
                        let tx = tx.clone();
                        scope.spawn(move || {
                            let mut forward = |ev: BackendEvent| {
                                let _ = tx.send(ev);
                            };
                            send_completion(
                                agent,
                                port,
                                token_ref,
                                req,
                                engine,
                                cancel,
                                &mut forward,
                            )
                        })
                    })
                    .collect();
                drop(tx);
                for ev in rx {
                    on_event(ev);
                }
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or(Err(BackendError::Crashed)))
                    .collect()
            });
            let mut gpu_crashed = false;
            for res in &wave_res {
                if matches!(res, Err(BackendError::Crashed))
                    && self.gpu_layers > 0
                    && self.fallback.is_some()
                {
                    gpu_crashed = true;
                    break;
                }
            }
            if gpu_crashed {
                self.probed = None;
                // После падения GPU переключаемся на CPU, сохраняем успешные
                // ответы волны и повторяем только упавшие запросы.
                kill_current();
                self.switch_to_cpu(wave[0].n_ctx);
                for (req, res) in wave.iter().zip(wave_res) {
                    match res {
                        Ok((text, truncated)) => {
                            self.record_truncation(truncated);
                            results.push(Ok(text));
                        }
                        Err(BackendError::Crashed) => {
                            let result = self
                                .ensure_context(req, cancel)
                                .and_then(|_| self.generate(req, cancel, on_event));
                            results.push(result);
                        }
                        Err(err) => results.push(Err(err)),
                    }
                }
                continue;
            }
            for res in wave_res {
                match res {
                    Ok((text, truncated)) => {
                        self.record_truncation(truncated);
                        results.push(Ok(text));
                    }
                    Err(err) => {
                        self.probed = None;
                        results.push(Err(err));
                    }
                }
            }
        }
        results
    }

    fn shutdown(&mut self) {
        // Жизненным циклом владеет idle-монитор/`summary::shutdown`: job не
        // должен гасить загруженную модель между запросами.
    }

    fn last_load_ms(&self) -> u64 {
        self.load_ms
    }

    fn last_truncated(&self) -> bool {
        self.last_truncated
    }

    fn truncated_generations(&self) -> usize {
        self.truncated_generations
    }

    fn effective_n_ctx(&self, requested: u32) -> u32 {
        SidecarBackend::effective_n_ctx(self, requested)
    }
}

fn kill_state(state: Option<SidecarState>) {
    let Some(mut state) = state else {
        return;
    };
    let _ = state.child.kill();
    let _ = state.child.wait();
    if let Some(path) = &state.token_path {
        let _ = std::fs::remove_file(path);
    }
}

pub fn kill_current() {
    let taken = {
        let mut cell = sidecar_cell().lock().unwrap_or_else(|e| e.into_inner());
        cell.take()
    };
    kill_state(taken);
    super::process::remove_record();
}

fn kill_if_idle() -> bool {
    let mut cell = sidecar_cell().lock().unwrap_or_else(|e| e.into_inner());
    if super::is_active() || super::qa::is_active() || cell.is_none() {
        return false;
    }
    let last_used = last_used().lock().unwrap_or_else(|e| e.into_inner());
    if last_used.elapsed() < IDLE_KILL {
        return false;
    }
    drop(last_used);
    let dead = cell.take();
    kill_state(dead);
    super::process::remove_record();
    true
}

pub fn loaded_model_sha() -> Option<String> {
    let dead = {
        let mut cell = sidecar_cell().lock().unwrap_or_else(|e| e.into_inner());
        let alive = cell
            .as_mut()
            .is_some_and(|state| state.child.try_wait().ok().flatten().is_none());
        if alive {
            return cell.as_ref().map(|state| state.model_sha.clone());
        }
        cell.take()
    };
    kill_state(dead);
    None
}

/// Idle 120 с: после job процесс живёт до таймера, новое job сбрасывает его.
pub fn arm_idle_monitor() {
    if IDLE_ARMED.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_secs(5));
        if super::is_active() || super::qa::is_active() {
            touch();
            continue;
        }
        let elapsed = last_used()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed();
        if elapsed >= IDLE_KILL && kill_if_idle() {
            super::pipeline::clear_reranker_cache();
            touch();
        }
    });
}

#[cfg(all(test, unix))]
pub(super) fn install_test_child(program: &str, args: &[&str]) -> u32 {
    let child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("test child");
    let pid = child.id();
    let token_path = std::env::temp_dir().join(format!("mr-sidecar-test-token-{pid}"));
    let mut cell = sidecar_cell().lock().unwrap_or_else(|e| e.into_inner());
    *cell = Some(SidecarState {
        child,
        port: 1,
        engine: EngineKind::LlamaCpp,
        model_sha: "test".to_string(),
        gpu_layers: 0,
        gpu_device: None,
        gpu_backend: None,
        token: "test".to_string(),
        token_path: Some(token_path),
    });
    pid
}

#[cfg(all(test, unix))]
pub(super) fn test_state_pid() -> Option<u32> {
    sidecar_cell()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|state| state.child.id())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod guard_tests {
    use super::*;

    #[test]
    fn spawn_failure_removes_token_file() {
        let env = crate::TempDataDir::new("sidecar-guard");
        let dir = env.path();

        let rt = RuntimeInfo {
            exe: dir.join("missing-llama-server"),
            dir: dir.to_path_buf(),
            version: "1".to_string(),
            commit: "test".to_string(),
        };
        let mut backend = SidecarBackend::new(&rt, "sha".to_string(), 2, 0, None, None, None, None);
        let req = GenerateRequest {
            model_path: dir.join("model.gguf"),
            system: String::new(),
            prompt: String::new(),
            max_tokens: 16,
            n_ctx: 8192,
            threads: 2,
            temperature: 0.2,
            top_p: 0.9,
            repeat_penalty: 1.0,
            presence_penalty: None,
            seed: 1,
            stop: vec![],
            grammar: None,
        };
        let err = backend
            .ensure_loaded_once(&req, &CancelToken::new())
            .unwrap_err();
        assert!(matches!(err, BackendError::Load(_)));
        assert!(
            !api_key_path().exists(),
            "токен должен удаляться при сбое spawn"
        );
    }
}
