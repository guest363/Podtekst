use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use crate::summary::backend::BackendError;
use crate::summary::config;

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 256 бит из двух UUIDv4 (по 122 бита OS RNG) через SHA-256: токен не
/// попадает в argv, только в файл 0600.
pub(super) fn new_token() -> String {
    let seed = format!("{}{}", uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    sha256_hex(seed.as_bytes())
}

pub(super) fn api_key_path() -> PathBuf {
    crate::summary::process::summary_dir().join("api-key.txt")
}

pub(super) fn write_token(path: &Path, token: &str) -> Result<(), BackendError> {
    crate::fsutil::write_atomic_private(path, format!("{token}\n").as_bytes())
        .map_err(|e| BackendError::Load(format!("token file: {e}")))
}

/// Порт удерживается слушателем до самого spawn: окно гонки сокращается до
/// drop→bind. Полностью закрыть его нельзя без передачи fd (shortcut: редкий
/// TOCTOU, апгрейд — socket activation); идентичность добивает bearer + `/props`.
pub(super) struct PortReservation {
    listener: std::net::TcpListener,
    port: u16,
}

impl PortReservation {
    pub(super) fn port(&self) -> u16 {
        self.port
    }

    pub(super) fn release(self) {
        drop(self.listener);
    }
}

pub(super) fn reserve_port() -> Result<PortReservation, BackendError> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|e| BackendError::Load(format!("port: {e}")))?;
    let port = listener
        .local_addr()
        .map(|addr| addr.port())
        .map_err(|e| BackendError::Load(format!("port: {e}")))?;
    Ok(PortReservation { listener, port })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::summary) enum EngineKind {
    LlamaCpp,
    RustingStrata,
}

#[derive(Clone, Copy)]
pub(super) struct GpuArgs<'a> {
    pub layers: u32,
    pub device: Option<&'a str>,
    pub integrated: Option<bool>,
}

/// Два слота с общим KV-буфером ускоряют пакетный декодинг map/verify (~1.7× на Qwen3.5-9B)
/// без удвоения памяти KV; на урезанном 8K CPU-контексте держим 1 слот.
pub(super) fn parallel_slots(n_ctx: u32) -> u32 {
    if n_ctx >= config::CONTEXT_STANDARD_RAM_TOKENS {
        2
    } else {
        1
    }
}

/// Без mlock/-march. Sampling задаётся в теле запроса, а не флагами сервера.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_args(
    model_path: &Path,
    port: u16,
    token_path: &Path,
    threads: u32,
    threads_batch: u32,
    n_ctx: u32,
    gpu: GpuArgs,
) -> Vec<String> {
    let slots = parallel_slots(n_ctx);
    // На встроенной графике (UMA) большие батчи 2048/512 превышают предел
    // времени очереди i915 rcs0 (hangcheck -> ErrorDeviceLost); 1024/256
    // укладываются в один квант планировщика.
    let (batch_size, ubatch_size) = if gpu.layers > 0 && gpu.integrated == Some(true) {
        ("1024", "256")
    } else {
        ("2048", "512")
    };
    let ngl_value = if gpu.layers > 0 {
        "auto".to_string()
    } else {
        "0".to_string()
    };
    let mut args = vec![
        "--model".to_string(),
        model_path.to_string_lossy().to_string(),
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        port.to_string(),
        "--parallel".to_string(),
        slots.to_string(),
        "--ctx-size".to_string(),
        n_ctx.to_string(),
        // Замер на 4B Q4/8 потоках: pp4096 54.6 против 50.1 t/s при 512/128,
        // RSS +63 МБ.
        "-b".to_string(),
        batch_size.to_string(),
        "-ub".to_string(),
        ubatch_size.to_string(),
        "--threads".to_string(),
        threads.to_string(),
        "--threads-batch".to_string(),
        threads_batch.max(threads).to_string(),
        // 16k контекста с q8 KV: память как у 8k f16, prefill заметно короче.
        "--flash-attn".to_string(),
        "on".to_string(),
        "--cache-type-k".to_string(),
        "q8_0".to_string(),
        "--cache-type-v".to_string(),
        "q8_0".to_string(),
        "--jinja".to_string(),
        "--no-webui".to_string(),
        "--reasoning".to_string(),
        "off".to_string(),
        "--api-key-file".to_string(),
        token_path.to_string_lossy().to_string(),
        "--log-disable".to_string(),
        "--n-gpu-layers".to_string(),
        ngl_value,
        "--alias".to_string(),
        config::model_id().to_string(),
    ];
    if slots > 1 {
        args.push("--kv-unified".to_string());
    }
    if gpu.layers > 0 {
        if let Some(device) = gpu.device.filter(|d| !d.is_empty() && *d != "Metal") {
            args.extend(["--device".to_string(), device.to_string()]);
        }
        // При нехватке VRAM llama.cpp сам снизит число слоёв вместо падения.
        args.extend(["--fit".to_string(), "on".to_string()]);
    }
    args
}

/// В RustingStrata каждый слот `--parallel` держит собственный KV на `--ctx` токенов;
/// на 100K-окне держим 1 слот, чтобы укладываться в 10 ГБ VRAM.
pub(super) fn strata_parallel_slots(n_ctx: u32) -> u32 {
    if n_ctx > config::CONTEXT_HIGH_RAM_TOKENS {
        1
    } else {
        parallel_slots(n_ctx)
    }
}

pub(super) fn build_strata_args(
    model_path: &Path,
    port: u16,
    token: &str,
    n_ctx: u32,
    use_gpu: bool,
) -> Vec<String> {
    let slots = strata_parallel_slots(n_ctx);
    let mut args = vec![
        "serve".to_string(),
        "--model".to_string(),
        model_path.to_string_lossy().to_string(),
        "--ctx".to_string(),
        n_ctx.to_string(),
        "--kv".to_string(),
        "q8".to_string(),
        "--addr".to_string(),
        format!("127.0.0.1:{port}"),
        "--alias".to_string(),
        config::model_id().to_string(),
        "--no-webui".to_string(),
        "--parallel".to_string(),
        slots.to_string(),
        // shortcut: RustingStrata принимает ключ только через --api-key; перейти на файл/env, когда появится.
        "--api-key".to_string(),
        token.to_string(),
        "--think".to_string(),
        "false".to_string(),
        "--reasoning-effort".to_string(),
        "none".to_string(),
    ];
    if use_gpu {
        args.extend(["--gpu".to_string(), "--device".to_string(), "0".to_string()]);
    }
    args
}

pub(in crate::summary) fn prepend_lib_path(cmd: &mut Command, dir: &Path, extra: Option<&Path>) {
    let key = if cfg!(windows) {
        "PATH"
    } else if cfg!(target_os = "macos") {
        "DYLD_LIBRARY_PATH"
    } else {
        "LD_LIBRARY_PATH"
    };
    let sep = if cfg!(windows) { ";" } else { ":" };
    let mut parts = vec![dir.to_string_lossy().to_string()];
    if let Some(parent) = extra.and_then(Path::parent) {
        parts.push(parent.to_string_lossy().to_string());
    }
    let prev = std::env::var(key).unwrap_or_default();
    if !prev.is_empty() {
        parts.push(prev);
    }
    cmd.env(key, parts.join(sep));
}

#[cfg(windows)]
pub(in crate::summary) fn hide_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub(in crate::summary) fn hide_window(_cmd: &mut Command) {}

pub(super) fn map_ureq(error: ureq::Error) -> BackendError {
    match error {
        ureq::Error::Status(code, _) => match code {
            401 | 403 => BackendError::Http("unauthorized".to_string()),
            503 => BackendError::Load(format!("status {code}")),
            500 => BackendError::Http("status 500".to_string()),
            _ => BackendError::Http(format!("status {code}")),
        },
        ureq::Error::Transport(_) => BackendError::Crashed,
    }
}

/// Убирает thinking и служебные токены chat-template поверх GBNF-выхода.
pub(super) fn sanitize_output(text: &str) -> String {
    let text = match text.rsplit_once("</think>") {
        Some((_, body)) => body,
        None if text.contains("<think>") => return String::new(),
        None => text.trim_start().strip_prefix(" thinking").unwrap_or(text),
    };
    text.replace("<|im_start|>", "")
        .replace("<|im_end|>", "")
        .trim()
        .to_string()
}

#[cfg(test)]
#[path = "helpers_tests.rs"]
mod tests;
