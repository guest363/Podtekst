#[cfg(all(test, unix))]
use std::process::{Command, Stdio};

#[cfg(all(test, unix))]
use super::helpers::EngineKind;
use super::{last_used, sidecar_cell, SidecarState, IDLE_KILL};

pub(super) fn kill_state(state: Option<SidecarState>) {
    let Some(mut state) = state else {
        return;
    };
    let _ = state.child.kill();
    let _ = state.child.wait();
    if let Some(path) = &state.token_path {
        let _ = std::fs::remove_file(path);
    }
}

pub(super) fn kill_if_idle() -> bool {
    let mut cell = sidecar_cell().lock().unwrap_or_else(|e| e.into_inner());
    if crate::summary::is_active() || crate::summary::qa::is_active() || cell.is_none() {
        return false;
    }
    let last_used = last_used().lock().unwrap_or_else(|e| e.into_inner());
    if last_used.elapsed() < IDLE_KILL {
        return false;
    }
    drop(last_used);
    let dead = cell.take();
    kill_state(dead);
    crate::summary::process::remove_record();
    true
}

#[cfg(all(test, unix))]
pub(in crate::summary) fn install_test_child(program: &str, args: &[&str]) -> u32 {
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
pub(in crate::summary) fn test_state_pid() -> Option<u32> {
    sidecar_cell()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|state| state.child.id())
}
