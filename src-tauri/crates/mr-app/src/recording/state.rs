use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::checkpoint::WavCheckpoint;

#[derive(Clone)]
pub(crate) struct RecordingState {
    pub(crate) is_recording: bool,
    pub(crate) start_time: u64,
    pub(crate) current_file: Option<String>,
    pub(crate) mode: String,
    /// Живой захват в `Arc`, чтобы `Clone` для `/api/status` работал.
    pub(crate) capture: Option<std::sync::Arc<Mutex<mr_audio::capture::CaptureSession>>>,
    pub(super) checkpoint: Option<Arc<WavCheckpoint>>,
    pub(crate) screen_session: Option<Arc<Mutex<Option<crate::screen::ScreenCaptureSession>>>>,
    pub(crate) session_id: Option<String>,
    /// Некритичные сбои старта: журнал и диагностика показывают их без падения записи.
    pub(crate) warnings: Vec<String>,
}

impl Default for RecordingState {
    fn default() -> Self {
        Self {
            is_recording: false,
            start_time: 0,
            current_file: None,
            mode: "split".to_string(),
            capture: None,
            checkpoint: None,
            screen_session: None,
            session_id: None,
            warnings: Vec::new(),
        }
    }
}

pub(crate) type RecordingStateCallback = Box<dyn Fn(bool) + Send + Sync + 'static>;
static RECORDING_STATE_CALLBACK: std::sync::OnceLock<Mutex<Option<RecordingStateCallback>>> =
    std::sync::OnceLock::new();

#[allow(dead_code)]
pub(crate) fn set_recording_state_callback(cb: RecordingStateCallback) {
    let slot = RECORDING_STATE_CALLBACK.get_or_init(|| Mutex::new(None));
    if let Ok(mut g) = slot.lock() {
        *g = Some(cb);
    }
}

pub(crate) fn notify_recording_state(is_recording: bool) {
    RECORDING_ACTIVE.store(is_recording, Ordering::Relaxed);
    if let Some(slot) = RECORDING_STATE_CALLBACK.get() {
        if let Ok(g) = slot.lock() {
            if let Some(cb) = g.as_ref() {
                cb(is_recording);
            }
        }
    }
}

static RECORDING_ACTIVE: AtomicBool = AtomicBool::new(false);
pub(super) static RECORDING_AUTO: AtomicBool = AtomicBool::new(false);
static LIFECYCLE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static LIFECYCLE_SNAPSHOT: Mutex<Option<RecordingState>> = Mutex::new(None);

/// Состояние записи с учётом идущего lifecycle: читатели не должны видеть
/// пустой `Default`, пока открываются устройства или финализируется WAV.
pub(crate) fn effective_state(state: &Arc<Mutex<RecordingState>>) -> RecordingState {
    let guard = state.lock().unwrap_or_else(|e| e.into_inner());
    // Снимок читаем под локом состояния: иначе lifecycle успевает завершиться
    // между двумя локами, и читатель видит пустой `Default` вместо нового состояния.
    match LIFECYCLE_SNAPSHOT.lock() {
        Ok(snapshot) => snapshot.as_ref().unwrap_or(&*guard).clone(),
        Err(_) => guard.clone(),
    }
}

pub(super) fn publish_lifecycle_state(st: &RecordingState) {
    if LIFECYCLE_IN_FLIGHT.load(Ordering::SeqCst) {
        if let Ok(mut snapshot) = LIFECYCLE_SNAPSHOT.lock() {
            *snapshot = Some(st.clone());
        }
    }
}

pub(super) fn publish_lifecycle_path(path: &Path, started: u64, mode: &str) {
    if LIFECYCLE_IN_FLIGHT.load(Ordering::SeqCst) {
        if let Ok(mut snapshot) = LIFECYCLE_SNAPSHOT.lock() {
            if let Some(current) = snapshot.as_mut() {
                current.is_recording = true;
                current.start_time = started;
                current.mode = mode.to_string();
                current.current_file = Some(path.to_string_lossy().to_string());
            }
        }
    }
}

/// Факт записи без доступа к состоянию: замена бинарников ffmpeg не должна
/// трогать файлы под работающим ffmpeg.
pub(crate) fn is_active() -> bool {
    RECORDING_ACTIVE.load(Ordering::Relaxed)
}

pub(crate) fn is_auto_recording() -> bool {
    RECORDING_AUTO.load(Ordering::SeqCst)
}

pub(crate) fn is_lifecycle_in_flight() -> bool {
    LIFECYCLE_IN_FLIGHT.load(Ordering::SeqCst)
}

pub(crate) fn clear_auto_started() {
    RECORDING_AUTO.store(false, Ordering::SeqCst);
}

/// Пока идёт открытие устройств или финализация WAV, мьютекс состояния
/// свободен: `/api/status`, `/api/journal` и CLI не должны ждать десятки секунд.
pub(super) fn lifecycle<R>(
    state: &Arc<Mutex<RecordingState>>,
    run: impl FnOnce(&mut RecordingState) -> R,
) -> R {
    static SERIAL: Mutex<()> = Mutex::new(());
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    LIFECYCLE_IN_FLIGHT.store(true, Ordering::SeqCst);
    let taken = {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(mut snapshot) = LIFECYCLE_SNAPSHOT.lock() {
            *snapshot = Some(guard.clone());
        }
        std::mem::take(&mut *guard)
    };
    let mut slot = StateSlot { state, taken };
    run(&mut slot.taken)
}

struct StateSlot<'a> {
    state: &'a Arc<Mutex<RecordingState>>,
    taken: RecordingState,
}

impl Drop for StateSlot<'_> {
    fn drop(&mut self) {
        let taken = std::mem::take(&mut self.taken);
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *guard = taken;
        if let Ok(mut snapshot) = LIFECYCLE_SNAPSHOT.lock() {
            *snapshot = None;
        }
        drop(guard);
        LIFECYCLE_IN_FLIGHT.store(false, Ordering::SeqCst);
    }
}
