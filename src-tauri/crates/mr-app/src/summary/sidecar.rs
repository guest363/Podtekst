use std::io::Read;
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::backend::{
    BackendError, BackendEvent, BackendInfo, CancelToken, GenerateRequest, SummaryBackend,
};
use super::config;
use super::runtime_locator::RuntimeInfo;
use helpers::{map_ureq, EngineKind};

mod generate;
pub(super) mod helpers;
mod lifecycle;
mod load;

use generate::{completion_body, send_completion};
#[cfg(test)]
use generate::{read_stream_with_meta, stream_cap};
#[cfg(all(test, unix))]
pub(in crate::summary) use lifecycle::{install_test_child, test_state_pid};
use lifecycle::{kill_if_idle, kill_state};
use load::auth;
#[cfg(test)]
use load::{health_ok, props_ok};
#[cfg(test)]
use std::path::Path;

const IDLE_KILL: Duration = Duration::from_secs(120);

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

pub fn kill_current() {
    let taken = {
        let mut cell = sidecar_cell().lock().unwrap_or_else(|e| e.into_inner());
        cell.take()
    };
    kill_state(taken);
    super::process::remove_record();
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

#[cfg(test)]
mod tests;

#[cfg(test)]
mod guard_tests;
