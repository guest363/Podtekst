use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::helpers::{
    self, api_key_path, build_args, build_strata_args, hide_window, new_token, parallel_slots,
    prepend_lib_path, reserve_port, write_token, EngineKind, GpuArgs,
};
use super::lifecycle::kill_state;
use super::{sidecar_cell, touch, SidecarBackend, SidecarState};
use crate::summary::backend::{BackendError, CancelToken, GenerateRequest, SummaryBackend};
use crate::summary::config;

/// Холодная загрузка 2.4 ГБ на занятой машине не укладывается в 10 с;
/// 30 с — запас, после которого сломанный runtime уже не ждём.
const HEALTH_WAIT: Duration = Duration::from_secs(30);
/// Крупная 35B MoE модель в RustingStrata требует больше времени на mmap и GPU-инициализацию.
const STRATA_HEALTH_WAIT: Duration = Duration::from_secs(180);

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

fn probe_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_millis(300))
            .timeout_read(Duration::from_millis(1000))
            .build()
    })
}

pub(super) fn auth(token: &str) -> String {
    format!("Bearer {token}")
}

pub(super) fn health_ok(port: u16, token: &str) -> bool {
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
pub(super) fn props_ok(port: u16, token: &str, model_path: &Path, n_ctx: u32) -> bool {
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

impl SidecarBackend {
    pub(super) fn effective_n_ctx(&self, requested: u32) -> u32 {
        self.ctx_cap
            .map_or(requested, |ceiling| requested.min(ceiling))
    }

    pub(super) fn slots_for(&self, n_ctx: u32) -> usize {
        let eff = self.effective_n_ctx(n_ctx);
        match self.engine {
            EngineKind::RustingStrata => helpers::strata_parallel_slots(eff) as usize,
            EngineKind::LlamaCpp => helpers::parallel_slots(eff) as usize,
        }
    }

    pub(super) fn ensure_context(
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

    pub(super) fn switch_to_cpu(&mut self, requested_ctx: u32) {
        self.runtime = self.fallback.take().expect("fallback checked");
        self.gpu_layers = 0;
        self.gpu_device = None;
        self.gpu_backend = None;
        self.gpu_integrated = None;
        self.ctx_cap = Some(config::cpu_fallback_context_tokens(requested_ctx));
        self.probed = None;
        crate::summary::gpu::invalidate_runtime_cache();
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

    pub(super) fn ensure_loaded_once(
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
        let start = crate::summary::process::start_time(pid).unwrap_or_default();
        let record = crate::summary::process::PidRecord {
            pid,
            start_time: start,
        };
        let _ = crate::summary::process::write_record(&record);
        let health_wait = match self.engine {
            EngineKind::LlamaCpp => HEALTH_WAIT,
            EngineKind::RustingStrata => STRATA_HEALTH_WAIT,
        };
        if let Err(e) = wait_health(&mut child, port, &token, health_wait, cancel) {
            let _ = child.kill();
            let _ = child.wait();
            crate::summary::process::remove_record();
            return Err(e);
        }
        if self.engine == EngineKind::LlamaCpp && !props_ok(port, &token, &req.model_path, n_ctx) {
            let _ = child.kill();
            let _ = child.wait();
            crate::summary::process::remove_record();
            return Err(BackendError::Load("props mismatch".to_string()));
        }
        self.load_ms += load_started.elapsed().as_millis() as u64;
        if self.engine == EngineKind::LlamaCpp {
            if let Err(error) = crate::summary::memory::check_peak(pid, n_ctx) {
                let _ = child.kill();
                let _ = child.wait();
                crate::summary::process::remove_record();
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

    pub(super) fn connection(
        &mut self,
        req: &GenerateRequest,
        cancel: &CancelToken,
    ) -> Result<(u16, String), BackendError> {
        self.ensure_loaded(req, cancel)?;
        let cell = sidecar_cell().lock().unwrap_or_else(|e| e.into_inner());
        let state = cell.as_ref().ok_or(BackendError::Crashed)?;
        Ok((state.port, state.token.clone()))
    }
}

fn error_peak(error: &crate::summary::memory::MemoryError) -> u64 {
    match error {
        crate::summary::memory::MemoryError::Peak { peak_mb } => *peak_mb,
        _ => 0,
    }
}
