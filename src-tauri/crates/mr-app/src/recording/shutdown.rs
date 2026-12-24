//! Финализация активной записи по SIGINT/SIGTERM (P7): чекпоинт останавливается,
//! затем из сырых дорожек собирается итоговый WAV и фиксируется имя записи.

use std::sync::atomic::{AtomicBool, Ordering};

static PENDING: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    // SAFETY: обработчик только выставляет atomic — это async-signal-safe.
    PENDING.store(true, Ordering::SeqCst);
}

pub fn install(state: std::sync::Arc<std::sync::Mutex<crate::recording::RecordingState>>) {
    // SAFETY: libc::signal получает указатель на extern "C" функцию с
    // сигнатурой sighandler_t; обработчик не обращается к общим данным.
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGHUP, on_signal as *const () as libc::sighandler_t);
    }
    std::thread::spawn(move || loop {
        if PENDING.load(Ordering::SeqCst) {
            crate::note!("Завершение по сигналу: финализирую запись…");
            crate::auto_detect::stop();
            while super::is_lifecycle_in_flight() {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            let recording = super::effective_state(&state).is_recording;
            if recording {
                let _ = super::stop_recording(&state, false);
            }
            crate::summary::shutdown();
            crate::crash::mark_clean();
            crate::logging::flush();
            crate::logging::shutdown();
            std::process::exit(0);
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    });
}
