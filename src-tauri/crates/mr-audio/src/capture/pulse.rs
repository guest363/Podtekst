//! Минимальный FFI к PulseAudio (`libpulse.so.0`), загружаемый в рантайме.
//!
//! Бинарник собирается без системных dev-зависимостей: библиотека
//! подгружается через `dlopen` при первом обращении к звуку. Такой путь
//! работает и с обычным PulseAudio, и с его совместимым сервером внутри
//! PipeWire, и в Flatpak-окружении, где нет ни `pactl`, ни `pw-record`.
//!
//! Используется только то, что нужно для записи: простой API `pa_simple`
//! (чтение сэмплов) и асинхронный API `pa_context` (список устройств).

#![cfg(target_os = "linux")]

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::OnceLock;

use libc::{dlclose, dlopen, dlsym};

pub const PA_SAMPLE_S16LE: c_int = 3;
pub const PA_STREAM_RECORD: c_int = 2;
pub const PA_CONTEXT_READY: c_int = 4;
pub const PA_CONTEXT_FAILED: c_int = 5;
pub const PA_CONTEXT_TERMINATED: c_int = 6;
pub const PA_CONTEXT_NOAUTOSPAWN: c_int = 0x0001;

const RTLD_NOW: c_int = 2;
const RTLD_LOCAL: c_int = 0;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PaSampleSpec {
    pub format: c_int,
    pub rate: u32,
    pub channels: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct PaChannelMap {
    channels: u8,
    map: [c_int; 32],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct PaCVolume {
    channels: u8,
    values: [u32; 32],
}

/// `pa_source_info` — раскладка 1:1 с `pulse/introspect.h` (лишние поля — указатели/скаляры).
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct PaSourceInfo {
    pub(super) name: *const c_char,
    pub(super) index: u32,
    description: *const c_char,
    sample_spec: PaSampleSpec,
    channel_map: PaChannelMap,
    owner_module: u32,
    volume: PaCVolume,
    mute: c_int,
    pub(super) monitor_of_sink: u32,
    pub(super) monitor_of_sink_name: *const c_char,
    latency: u64,
    driver: *const c_char,
    flags: c_int,
    proplist: *mut c_void,
    configured_latency: u64,
    base_volume: u32,
    state: c_int,
    n_volume_steps: u32,
    card: u32,
    n_ports: u32,
    ports: *mut c_void,
    active_port: *mut c_void,
    n_formats: u32,
    formats: *mut c_void,
}

// Контроль соответствия ABI: размеры сверены с системными заголовками pulse 17
// (компиляция C-пробы sizeof/offsetof); при смене ABI pulse эти ассерты
// остановят сборку вместо молчалирого segfault.
const _: () = assert!(std::mem::size_of::<PaSourceInfo>() == 416);
const _: () = assert!(std::mem::size_of::<PaChannelMap>() == 132);
const _: () = assert!(std::mem::size_of::<PaCVolume>() == 132);
const _: () = assert!(std::mem::size_of::<PaSampleSpec>() == 12);
const _: () = assert!(std::mem::size_of::<PaBufferAttr>() == 20);

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PaBufferAttr {
    pub maxlength: u32,
    pub tlength: u32,
    pub prebuf: u32,
    pub minreq: u32,
    pub fragsize: u32,
}

#[repr(C)]
struct PaServerInfo {
    user_name: *const c_char,
    host_name: *const c_char,
    server_version: *const c_char,
    server_name: *const c_char,
    sample_spec: PaSampleSpec,
    default_sink_name: *const c_char,
    default_source_name: *const c_char,
    cookie: u32,
    channel_map: PaChannelMap,
}
const _: () = assert!(std::mem::size_of::<PaServerInfo>() == 200);

type PaSimpleNew = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    c_int,
    *const c_char,
    *const c_char,
    *const PaSampleSpec,
    *const PaChannelMap,
    *const c_void,
    *mut c_int,
) -> *mut c_void;
// pa_simple_read возвращает int (0 = успех, < 0 = ошибка) и заполняет весь буфер.
type PaSimpleRead = unsafe extern "C" fn(*mut c_void, *mut c_void, usize, *mut c_int) -> c_int;
type PaSimpleFree = unsafe extern "C" fn(*mut c_void);
type PaStrerror = unsafe extern "C" fn(c_int) -> *const c_char;

type PaMainloopNew = unsafe extern "C" fn() -> *mut c_void;
type PaMainloopGetApi = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type PaMainloopIterate = unsafe extern "C" fn(*mut c_void, c_int, *mut c_int) -> c_int;
type PaMainloopQuit = unsafe extern "C" fn(*mut c_void, c_int);
type PaMainloopFree = unsafe extern "C" fn(*mut c_void);

type PaContextNew = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void;
type PaContextConnect =
    unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *const c_void) -> c_int;
type PaContextSetStateCallback =
    unsafe extern "C" fn(*mut c_void, Option<PaContextNotifyCb>, *mut c_void);
type PaContextGetState = unsafe extern "C" fn(*mut c_void) -> c_int;
type PaContextDisconnect = unsafe extern "C" fn(*mut c_void);
type PaContextUnref = unsafe extern "C" fn(*mut c_void);
type PaOperationUnref = unsafe extern "C" fn(*mut c_void);
type PaContextGetSourceInfoList =
    unsafe extern "C" fn(*mut c_void, Option<PaSourceInfoCb>, *mut c_void) -> *mut c_void;
type PaContextGetServerInfo =
    unsafe extern "C" fn(*mut c_void, Option<PaServerInfoCb>, *mut c_void) -> *mut c_void;
type PaContextGetSourceOutputInfoList = unsafe extern "C" fn(
    *mut c_void,
    Option<super::pulse_detect::PaSourceOutputInfoCb>,
    *mut c_void,
) -> *mut c_void;
type PaContextGetSinkInputInfoList = unsafe extern "C" fn(
    *mut c_void,
    Option<super::pulse_detect::PaSinkInputInfoCb>,
    *mut c_void,
) -> *mut c_void;
type PaProplistGets = unsafe extern "C" fn(*const c_void, *const c_char) -> *const c_char;

pub(super) type PaContextNotifyCb = unsafe extern "C" fn(*mut c_void, *mut c_void);
type PaSourceInfoCb = unsafe extern "C" fn(*mut c_void, *const PaSourceInfo, c_int, *mut c_void);
type PaServerInfoCb = unsafe extern "C" fn(*mut c_void, *const PaServerInfo, *mut c_void);

/// Закрывает библиотеку и при ошибке загрузки, и при Drop: иначе хендл утекает.
struct DlHandle(*mut c_void);

impl Drop for DlHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { dlclose(self.0) };
        }
    }
}

/// Загруженная библиотека PulseAudio: основной API из `libpulse.so.0`,
/// простой потоковый API `pa_simple_*` — из `libpulse-simple.so.0`.
pub struct PulseLib {
    // simple закрывается первым: он зависит от основного handle.
    _simple_handle: DlHandle,
    _handle: DlHandle,
    simple_new: PaSimpleNew,
    simple_read: PaSimpleRead,
    simple_free: PaSimpleFree,
    strerror: PaStrerror,
    pub(super) mainloop_new: PaMainloopNew,
    pub(super) mainloop_get_api: PaMainloopGetApi,
    pub(super) mainloop_iterate: PaMainloopIterate,
    pub(super) mainloop_quit: PaMainloopQuit,
    pub(super) mainloop_free: PaMainloopFree,
    pub(super) context_new: PaContextNew,
    pub(super) context_connect: PaContextConnect,
    pub(super) context_set_state_callback: PaContextSetStateCallback,
    pub(super) context_get_state: PaContextGetState,
    pub(super) context_disconnect: PaContextDisconnect,
    pub(super) context_unref: PaContextUnref,
    pub(super) operation_unref: PaOperationUnref,
    pub(super) context_get_source_info_list: PaContextGetSourceInfoList,
    context_get_server_info: PaContextGetServerInfo,
    pub(super) context_get_source_output_info_list: PaContextGetSourceOutputInfoList,
    pub(super) context_get_sink_input_info_list: PaContextGetSinkInputInfoList,
    pub(super) proplist_gets: PaProplistGets,
}

unsafe impl Send for PulseLib {}
unsafe impl Sync for PulseLib {}

#[derive(Debug, Clone)]
pub struct PulseError(pub String);

impl std::fmt::Display for PulseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for PulseError {}

// Типы полей заданы в структуре PulseLib; clippy не видит их через macro_rules!.
#[allow(clippy::missing_transmute_annotations)]
macro_rules! sym {
    ($lib:expr, $name:literal) => {{
        let cname = CString::new($name).expect("имя символа без нуля");
        let ptr = unsafe { dlsym($lib, cname.as_ptr()) };
        if ptr.is_null() {
            return Err(PulseError(format!("в libpulse нет символа {}", $name)));
        }
        unsafe { std::mem::transmute(ptr) }
    }};
}

fn try_dlopen(names: &[&str]) -> Option<*mut c_void> {
    for name in names {
        let cname = CString::new(*name).expect("имя библиотеки без нуля");
        let handle = unsafe { dlopen(cname.as_ptr(), RTLD_NOW | RTLD_LOCAL) };
        if !handle.is_null() {
            return Some(handle);
        }
    }
    None
}

impl PulseLib {
    #[allow(clippy::missing_transmute_annotations)]
    fn load() -> Result<Self, PulseError> {
        let handle = DlHandle(
            try_dlopen(&["libpulse.so.0", "libpulse.so"])
                .ok_or_else(|| PulseError("не удалось загрузить libpulse.so.0".into()))?,
        );
        // pa_simple_* живут в отдельной библиотеке-обёртке; без неё захват невозможен.
        let simple = DlHandle(
            try_dlopen(&["libpulse-simple.so.0", "libpulse-simple.so"])
                .ok_or_else(|| PulseError("не удалось загрузить libpulse-simple.so.0".into()))?,
        );
        let simple_new = sym!(simple.0, "pa_simple_new");
        let simple_read = sym!(simple.0, "pa_simple_read");
        let simple_free = sym!(simple.0, "pa_simple_free");
        let strerror = sym!(handle.0, "pa_strerror");
        let mainloop_new = sym!(handle.0, "pa_mainloop_new");
        let mainloop_get_api = sym!(handle.0, "pa_mainloop_get_api");
        let mainloop_iterate = sym!(handle.0, "pa_mainloop_iterate");
        let mainloop_quit = sym!(handle.0, "pa_mainloop_quit");
        let mainloop_free = sym!(handle.0, "pa_mainloop_free");
        let context_new = sym!(handle.0, "pa_context_new");
        let context_connect = sym!(handle.0, "pa_context_connect");
        let context_set_state_callback = sym!(handle.0, "pa_context_set_state_callback");
        let context_get_state = sym!(handle.0, "pa_context_get_state");
        let context_disconnect = sym!(handle.0, "pa_context_disconnect");
        let context_unref = sym!(handle.0, "pa_context_unref");
        let operation_unref = sym!(handle.0, "pa_operation_unref");
        let context_get_source_info_list = sym!(handle.0, "pa_context_get_source_info_list");
        let context_get_server_info = sym!(handle.0, "pa_context_get_server_info");
        let context_get_source_output_info_list =
            sym!(handle.0, "pa_context_get_source_output_info_list");
        let context_get_sink_input_info_list =
            sym!(handle.0, "pa_context_get_sink_input_info_list");
        let proplist_gets = sym!(handle.0, "pa_proplist_gets");
        Ok(Self {
            _handle: handle,
            _simple_handle: simple,
            simple_new,
            simple_read,
            simple_free,
            strerror,
            mainloop_new,
            mainloop_get_api,
            mainloop_iterate,
            mainloop_quit,
            mainloop_free,
            context_new,
            context_connect,
            context_set_state_callback,
            context_get_state,
            context_disconnect,
            context_unref,
            operation_unref,
            context_get_source_info_list,
            context_get_server_info,
            context_get_source_output_info_list,
            context_get_sink_input_info_list,
            proplist_gets,
        })
    }
}

pub fn lib() -> Result<&'static PulseLib, PulseError> {
    static LIB: OnceLock<Result<PulseLib, PulseError>> = OnceLock::new();
    LIB.get_or_init(PulseLib::load)
        .as_ref()
        .map_err(|e| e.clone())
}

#[derive(Debug, Clone, Default)]
pub struct SourceEntry {
    pub name: String,
    pub description: String,
    pub muted: bool,
    pub monitor: bool,
}

#[derive(Debug, Clone, Default)]
pub struct PulseDevices {
    pub sources: Vec<SourceEntry>,
    pub default_source: Option<String>,
    pub default_sink: Option<String>,
}

#[derive(Default)]
struct CollectState {
    sources: Vec<SourceEntry>,
    sources_done: bool,
}

struct ContextState {
    mainloop: *mut c_void,
    requested: bool,
    collect: CollectState,
    default_source: Option<String>,
    default_sink: Option<String>,
    server_done: bool,
    failed: bool,
}

fn all_done(state: &ContextState) -> bool {
    state.collect.sources_done && state.server_done
}

unsafe extern "C" fn on_source(
    _ctx: *mut c_void,
    info: *const PaSourceInfo,
    eol: c_int,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    let state = unsafe { &mut *(userdata as *mut ContextState) };
    if eol != 0 {
        state.collect.sources_done = true;
        if all_done(state) {
            quit_mainloop(state);
        }
        return;
    }
    if info.is_null() {
        return;
    }
    let info = unsafe { &*info };
    let name = cstr_to_string(info.name);
    let description = cstr_to_string(info.description);
    // В PulseAudio PA_INVALID_INDEX == u32::MAX (-1). Если это не монитор, monitor_of_sink равен PA_INVALID_INDEX.
    let is_monitor_sink = info.monitor_of_sink != u32::MAX && !info.monitor_of_sink_name.is_null();
    let monitor = is_monitor_sink || name.ends_with(".monitor");
    state.collect.sources.push(SourceEntry {
        name,
        description,
        muted: info.mute != 0,
        monitor,
    });
}

unsafe extern "C" fn on_server_info(
    _ctx: *mut c_void,
    info: *const PaServerInfo,
    userdata: *mut c_void,
) {
    if userdata.is_null() {
        return;
    }
    let state = unsafe { &mut *(userdata as *mut ContextState) };
    if !info.is_null() {
        let info = unsafe { &*info };
        let sink = cstr_to_string(info.default_sink_name);
        let source = cstr_to_string(info.default_source_name);
        state.default_sink = (!sink.is_empty()).then_some(sink);
        state.default_source = (!source.is_empty()).then_some(source);
    }
    state.server_done = true;
    if all_done(state) {
        quit_mainloop(state);
    }
}

fn quit_mainloop(state: &mut ContextState) {
    if state.mainloop.is_null() {
        return;
    }
    if let Ok(lib) = lib() {
        unsafe { (lib.mainloop_quit)(state.mainloop, 0) };
    }
}

unsafe extern "C" fn on_state(ctx: *mut c_void, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    let state = unsafe { &mut *(userdata as *mut ContextState) };
    let Ok(lib) = lib() else { return };
    // ctx приходит от libpulse: во время connect поле состояния ещё не заполнено.
    let st = unsafe { (lib.context_get_state)(ctx) };
    if st == PA_CONTEXT_READY && !state.requested {
        state.requested = true;
        let mut null_op = false;
        unsafe {
            let op = (lib.context_get_source_info_list)(ctx, Some(on_source), userdata);
            if op.is_null() {
                null_op = true;
            } else {
                (lib.operation_unref)(op);
            }
            let op = (lib.context_get_server_info)(ctx, Some(on_server_info), userdata);
            if op.is_null() {
                null_op = true;
            } else {
                (lib.operation_unref)(op);
            }
        }
        if null_op {
            state.failed = true;
            if !state.mainloop.is_null() {
                unsafe { (lib.mainloop_quit)(state.mainloop, 1) };
            }
        }
    } else if st == PA_CONTEXT_FAILED || st == PA_CONTEXT_TERMINATED {
        state.failed = true;
        if !state.mainloop.is_null() {
            unsafe { (lib.mainloop_quit)(state.mainloop, 1) };
        }
    }
}

/// Строка C → Rust (NULL безопасен).
pub(super) fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }.to_string_lossy().to_string()
}

/// Общая обвязка mainloop+context PulseAudio: живут в пределах вызова,
/// обход ограничен временем. `tick` получает состояние, контекст и mainloop
/// на каждой итерации; true означает «пора остановиться». Освобождение в
/// обратном порядке: context (disconnect → unref), mainloop.
pub(super) fn with_context<T>(
    lib: &PulseLib,
    client_name: &str,
    timeout: std::time::Duration,
    state_cb: PaContextNotifyCb,
    state: &mut T,
    mut tick: impl FnMut(*mut T, *mut c_void, *mut c_void) -> bool,
) -> Result<(), PulseError> {
    // SAFETY: mainloop, контекст и колбэк живут в пределах одного вызова;
    // state не перемещается, пока mainloop крутится.
    unsafe {
        let mainloop = (lib.mainloop_new)();
        if mainloop.is_null() {
            return Err(PulseError("не удалось создать mainloop PulseAudio".into()));
        }
        let api = (lib.mainloop_get_api)(mainloop);
        let name = CString::new(client_name).expect("имя клиента без нуля");
        let ctx = (lib.context_new)(api, name.as_ptr());
        if ctx.is_null() {
            (lib.mainloop_free)(mainloop);
            return Err(PulseError("не удалось создать контекст PulseAudio".into()));
        }
        let userdata = state as *mut T as *mut c_void;
        let state_ptr = userdata as *mut T;
        (lib.context_set_state_callback)(ctx, Some(state_cb), userdata);
        let rc = (lib.context_connect)(
            ctx,
            std::ptr::null(),
            PA_CONTEXT_NOAUTOSPAWN,
            std::ptr::null(),
        );
        if rc < 0 {
            (lib.context_unref)(ctx);
            (lib.mainloop_free)(mainloop);
            return Err(PulseError(format!(
                "не удалось подключиться к PulseAudio ({rc})"
            )));
        }
        // Обход с предельным временем: mainloop в неблокирующем режиме,
        // иначе iterate(block=1) может повиснуть на замолчавшем сервере.
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if tick(state_ptr, ctx, mainloop) || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Колбэк снимается до disconnect: собственный TERMINATED иначе
        // ставит в состояние `failed`, и готовый снимок отбрасывается.
        (lib.context_set_state_callback)(ctx, None, std::ptr::null_mut());
        (lib.context_disconnect)(ctx);
        (lib.context_unref)(ctx);
        (lib.mainloop_free)(mainloop);
    }
    Ok(())
}

/// Поток записи PulseAudio (`pa_simple`).
///
/// Указатель непрозрачен; `pa_simple` не потокобезопасен, поэтому владение
/// переносится в поток захвата один раз (`Send`), без `Copy`/`Sync`.
pub struct StreamHandle(pub *mut c_void);

unsafe impl Send for StreamHandle {}

impl PulseLib {
    pub fn devices(&self) -> Result<PulseDevices, PulseError> {
        let mut state = ContextState {
            mainloop: std::ptr::null_mut(),
            requested: false,
            collect: CollectState::default(),
            default_source: None,
            default_sink: None,
            server_done: false,
            failed: false,
        };
        with_context(
            self,
            "podtekst",
            std::time::Duration::from_secs(4),
            on_state,
            &mut state,
            |state, _ctx, mainloop| {
                // SAFETY: состояние живёт до конца with_context; borrow не пересекает mainloop_iterate.
                unsafe { (*state).mainloop = mainloop };
                // SAFETY: mainloop жив до конца with_context.
                let iter = unsafe { (self.mainloop_iterate)(mainloop, 0, std::ptr::null_mut()) };
                let state = unsafe { &mut *state };
                iter < 0 || state.failed || all_done(state)
            },
        )?;
        let complete = state.requested && !state.failed && all_done(&state);
        if !complete {
            return Err(PulseError(
                "не удалось получить список устройств PulseAudio".to_string(),
            ));
        }
        Ok(PulseDevices {
            sources: state.collect.sources,
            default_source: state.default_source,
            default_sink: state.default_sink,
        })
    }

    pub fn open_capture(
        &self,
        device: Option<&str>,
        stream_name: &str,
        rate: u32,
    ) -> Result<StreamHandle, PulseError> {
        let spec = PaSampleSpec {
            format: PA_SAMPLE_S16LE,
            rate,
            channels: 1,
        };
        let app = CString::new("podtekst").expect("имя приложения без нуля");
        let dev = device.map(|d| CString::new(d).unwrap_or_default());
        let stream = CString::new(stream_name).expect("имя потока без нуля");
        let mut err: c_int = 0;
        let attr = PaBufferAttr {
            maxlength: u32::MAX,
            tlength: u32::MAX,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: 1024,
        };
        let handle = unsafe {
            (self.simple_new)(
                std::ptr::null(),
                app.as_ptr(),
                PA_STREAM_RECORD,
                dev.as_ref().map(|d| d.as_ptr()).unwrap_or(std::ptr::null()),
                stream.as_ptr(),
                &spec,
                std::ptr::null(),
                &attr as *const _ as *const c_void,
                &mut err,
            )
        };
        if handle.is_null() {
            let msg = unsafe { cstr_to_string((self.strerror)(err)) };
            return Err(PulseError(format!(
                "PulseAudio не открыл поток «{stream_name}»{}: {msg}",
                device.map(|d| format!(" ({d})")).unwrap_or_default()
            )));
        }
        Ok(StreamHandle(handle))
    }

    pub fn read(&self, handle: &StreamHandle, buf: &mut [u8]) -> Result<usize, PulseError> {
        let mut err: c_int = 0;
        let n = unsafe {
            (self.simple_read)(
                handle.0,
                buf.as_mut_ptr() as *mut c_void,
                buf.len(),
                &mut err,
            )
        };
        if n < 0 {
            let msg = unsafe { cstr_to_string((self.strerror)(err)) };
            return Err(PulseError(format!(
                "чтение потока PulseAudio не удалось: {msg}"
            )));
        }
        // Успех = весь запрошенный буфер заполнен (blocking-чтение pa_simple).
        Ok(buf.len())
    }

    pub fn close(&self, handle: StreamHandle) {
        if !handle.0.is_null() {
            unsafe { (self.simple_free)(handle.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Живой сервер PipeWire/Pulse: готовый снимок переживает разрыв контекста.
    /// Регрессия 1.8.14 - собственный TERMINATED помечал снимок как сбой, выбор
    /// микрофона падал в резервный каталог, автозапись не видела клиентов.
    #[test]
    fn live_server_snapshot_survives_teardown() {
        // Без сервера (CI, контейнер) проверять нечего.
        let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else {
            return;
        };
        if !std::path::Path::new(&runtime).join("pulse/native").exists() {
            return;
        }
        let lib = lib().expect("libpulse загружена");
        let devices = lib.devices().expect("устройства живого сервера");
        if let Some(default) = &devices.default_source {
            assert!(
                devices.sources.iter().any(|s| &s.name == default),
                "источник по умолчанию обязан быть в списке"
            );
        }

        // Чужой захват (свой pid детектор отфильтровывает); без утилиты часть пропускается.
        // parecord - симлинк на pacat, поэтому ищем по application.name.
        let raw = std::env::temp_dir().join(format!("mr-pulse-{}.raw", std::process::id()));
        let Ok(mut recorder) = std::process::Command::new("parecord").arg(&raw).spawn() else {
            return;
        };
        let mut seen = false;
        for _ in 0..20 {
            seen = super::super::active_audio_clients()
                .iter()
                .any(|c| c.app_name.as_deref() == Some("parecord"));
            if seen {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = recorder.kill();
        let _ = recorder.wait();
        let _ = std::fs::remove_file(&raw);
        assert!(seen, "чужой захват не попал в снимок активных клиентов");
    }
}
