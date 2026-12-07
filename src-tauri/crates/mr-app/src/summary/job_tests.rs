use super::*;

fn alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        // SAFETY: signal 0 только проверяет существование PID.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }
}

#[test]
fn cancel_kills_generation_child_and_releases_slot() {
    let _guard = crate::TEST_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *job_cell() = None;
    let reservation = reserve("cancel.wav".to_string()).expect("слот занят");
    let job_id = reservation.job().id.clone();
    let job = reservation.disarm();
    let pid = sidecar::install_test_child("sleep", &["30"]);
    let worker_job = job.clone();
    let worker = std::thread::spawn(move || {
        while !worker_job.cancel.is_cancelled() {
            std::thread::sleep(Duration::from_millis(10));
        }
        super::super::runner::cancel_sidecar(&worker_job);
        drop(JobFinish {
            id: worker_job.id.clone(),
        });
    });
    assert!(cancel(&job_id));
    let started = Instant::now();
    while alive(pid) && started.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(pid), "generation-child пережил отмену");
    worker.join().unwrap();
    assert!(!is_active(), "слот job не освобождён");
    #[cfg(feature = "onnx")]
    assert!(
        !crate::transcribe::events::is_summary_active(),
        "счётчик активности не вернулся в ноль"
    );
    assert!(
        sidecar::test_state_pid().is_none(),
        "sidecar state остался после kill"
    );
}

#[test]
fn progress_touch_resets_watchdog() {
    let _guard = crate::TEST_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *job_cell() = None;
    let reservation = reserve("watchdog.wav".to_string()).expect("слот занят");
    let job = reservation.job().clone();
    std::thread::sleep(Duration::from_millis(20));
    assert!(job.progress_elapsed() >= Duration::from_millis(20));
    job.touch_progress();
    assert!(job.progress_elapsed() < Duration::from_millis(20));
    drop(reservation);
}

#[test]
fn double_reserve_yields_one_slot() {
    let _guard = crate::TEST_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *job_cell() = None;
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|i| {
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                reserve(format!("race-{i}.wav"))
            })
        })
        .collect();
    let winners: Vec<Reservation> = handles
        .into_iter()
        .filter_map(|handle| handle.join().unwrap().ok())
        .collect();
    assert_eq!(winners.len(), 1, "две заявки заняли слот");
    assert!(is_active());
    drop(winners);
    assert!(!is_active(), "drop резерва не освободил слот");
    #[cfg(feature = "onnx")]
    assert!(
        !crate::transcribe::events::is_summary_active(),
        "счётчик после резерва не вернулся в ноль"
    );
}

#[test]
fn last_error_tracks_file_and_clears_on_reset() {
    let _guard = crate::TEST_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    clear_last_error("err-a.wav");
    record_last_error(
        "err-a.wav".to_string(),
        "job-1".to_string(),
        "timeout",
        "map",
        true,
    );
    let shown = last_error_json("err-a.wav").expect("ошибка должна отдаваться для файла");
    assert_eq!(shown["job_id"], "job-1");
    assert_eq!(shown["code"], "timeout");
    assert_eq!(shown["phase"], "map");
    assert_eq!(shown["retryable"], true);
    assert!(last_error_json("err-b.wav").is_none());
    clear_last_error("err-a.wav");
    assert!(last_error_json("err-a.wav").is_none());
}
