use std::time::{Duration, Instant};

use mr_audio::capture::{ActiveAudioClient, CaptureState, DetectionCapability};

use super::detector::{Detector, DetectorAction, TickContext};
use crate::config::AutoDetectMode;

fn client_state(pid: u32, process: &str, capture: CaptureState, render: bool) -> ActiveAudioClient {
    ActiveAudioClient {
        pid: Some(pid),
        process: Some(process.to_string()),
        app_name: None,
        capture,
        has_active_render: render,
    }
}

fn client(pid: u32, process: &str, render: bool) -> ActiveAudioClient {
    client_state(pid, process, CaptureState::Active, render)
}

fn idle_ctx() -> TickContext {
    TickContext {
        is_recording: false,
        is_auto_recording: false,
        lifecycle_in_flight: false,
        self_pid: 9999,
    }
}

fn auto_rec_ctx() -> TickContext {
    TickContext {
        is_recording: true,
        is_auto_recording: true,
        ..idle_ctx()
    }
}

fn tick(
    d: &mut Detector,
    t0: Instant,
    sec: u64,
    mode: AutoDetectMode,
    clients: &[ActiveAudioClient],
    ctx: TickContext,
) -> Vec<DetectorAction> {
    d.tick(
        t0 + Duration::from_secs(sec),
        mode,
        DetectionCapability::Process,
        clients,
        ctx,
    )
}

#[test]
fn native_app_debounces_starts_and_stops_after_cooldown() {
    let (mut d, t0) = (Detector::new(), Instant::now());
    let zoom = [client(42, "Zoom.exe", false)];

    assert!(tick(&mut d, t0, 0, AutoDetectMode::Auto, &zoom, idle_ctx()).is_empty());
    assert_eq!(
        tick(&mut d, t0, 2, AutoDetectMode::Auto, &zoom, idle_ctx()),
        vec![DetectorAction::StartAutoRecording { slug: "zoom" }]
    );
    assert!(tick(&mut d, t0, 11, AutoDetectMode::Auto, &[], auto_rec_ctx()).is_empty());
    assert_eq!(
        tick(&mut d, t0, 12, AutoDetectMode::Auto, &[], auto_rec_ctx()),
        vec![DetectorAction::StopAutoRecording { slug: "zoom" }]
    );
}

#[test]
fn browser_requires_active_render() {
    let (mut d, t0) = (Detector::new(), Instant::now());
    let mic_only = [client(10, "chrome.exe", false)];
    for s in [0, 2, 4] {
        assert!(tick(&mut d, t0, s, AutoDetectMode::Auto, &mic_only, idle_ctx()).is_empty());
    }
    let call = [client(10, "chrome.exe", true)];
    assert!(tick(&mut d, t0, 6, AutoDetectMode::Auto, &call, idle_ctx()).is_empty());
    assert_eq!(
        tick(&mut d, t0, 8, AutoDetectMode::Auto, &call, idle_ctx()),
        vec![DetectorAction::StartAutoRecording { slug: "chrome" }]
    );
}

#[test]
fn manual_recording_is_never_auto_stopped_and_manual_stop_suppresses() {
    let (mut d, t0) = (Detector::new(), Instant::now());
    let teams = [client(7, "ms-teams.exe", true)];
    let manual = TickContext {
        is_recording: true,
        is_auto_recording: false,
        ..idle_ctx()
    };
    assert!(tick(&mut d, t0, 0, AutoDetectMode::Auto, &[], manual).is_empty());

    for s in [0, 2] {
        let _ = tick(&mut d, t0, s, AutoDetectMode::Auto, &teams, idle_ctx());
    }
    d.on_manual_stop();
    for s in [4, 6, 8, 10, 12, 22, 24] {
        let active = if (12..24).contains(&s) {
            &[][..]
        } else {
            &teams[..]
        };
        assert!(tick(&mut d, t0, s, AutoDetectMode::Auto, active, idle_ctx()).is_empty());
    }
    assert_eq!(
        tick(&mut d, t0, 26, AutoDetectMode::Auto, &teams, idle_ctx()),
        vec![DetectorAction::StartAutoRecording { slug: "teams" }]
    );
}

#[test]
fn dismiss_and_start_failure_suppress_until_mic_released() {
    let (mut d, t0) = (Detector::new(), Instant::now());
    let tg = [client(5, "Telegram.exe", false)];

    let mut last = Vec::new();
    for s in [0, 2] {
        last = tick(&mut d, t0, s, AutoDetectMode::Notify, &tg, idle_ctx());
    }
    assert_eq!(
        last,
        vec![DetectorAction::NotifyCall {
            slug: "telegram",
            label: "Telegram",
        }]
    );
    assert!(d.prompt().is_some());
    d.on_dismiss();
    assert!(d.prompt().is_none());
    assert!(tick(&mut d, t0, 4, AutoDetectMode::Notify, &tg, idle_ctx()).is_empty());

    let mut d2 = Detector::new();
    for s in [0, 2] {
        let _ = tick(&mut d2, t0, s, AutoDetectMode::Auto, &tg, idle_ctx());
    }
    d2.on_auto_start_failed();
    for s in [4, 6, 8] {
        assert!(tick(&mut d2, t0, s, AutoDetectMode::Auto, &tg, idle_ctx()).is_empty());
    }
}

#[test]
fn device_only_forces_notify_self_excluded_and_off_resets() {
    let (mut d, t0) = (Detector::new(), Instant::now());
    let anon = [ActiveAudioClient {
        pid: None,
        process: None,
        app_name: None,
        capture: CaptureState::Active,
        has_active_render: false,
    }];
    let mut acts = Vec::new();
    for s in [0, 2] {
        acts = d.tick(
            t0 + Duration::from_secs(s),
            AutoDetectMode::Auto,
            DetectionCapability::DeviceOnly,
            &anon,
            idle_ctx(),
        );
    }
    assert_eq!(
        acts,
        vec![DetectorAction::NotifyCall {
            slug: "call",
            label: "Звонок",
        }]
    );
    assert!(d.prompt().is_some());
    d.tick(
        t0 + Duration::from_secs(4),
        AutoDetectMode::Off,
        DetectionCapability::DeviceOnly,
        &anon,
        idle_ctx(),
    );
    assert!(d.prompt().is_none());

    let self_client = [
        client(9999, "Zoom.exe", true),
        client(12, "podtekst.exe", true),
    ];
    let mut d2 = Detector::new();
    for s in [0, 2, 4] {
        assert!(tick(
            &mut d2,
            t0,
            s,
            AutoDetectMode::Auto,
            &self_client,
            idle_ctx()
        )
        .is_empty());
    }
}

#[test]
fn lifecycle_in_flight_skips_tick_without_advancing() {
    let (mut d, t0) = (Detector::new(), Instant::now());
    let zoom = [client(42, "Zoom.exe", false)];
    let busy = TickContext {
        lifecycle_in_flight: true,
        ..idle_ctx()
    };
    for s in [0, 2, 4, 6] {
        assert!(tick(&mut d, t0, s, AutoDetectMode::Auto, &zoom, busy).is_empty());
    }
}

#[test]
fn macos_helper_roles_and_avconferenced_match() {
    let t0 = Instant::now();
    for (proc_name, mode, expected) in [
        (
            "com.google.Chrome.helper.audio",
            AutoDetectMode::Auto,
            DetectorAction::StartAutoRecording { slug: "chrome" },
        ),
        (
            "com.hnc.Discord.helper.renderer",
            AutoDetectMode::Notify,
            DetectorAction::NotifyCall {
                slug: "discord",
                label: "Discord",
            },
        ),
        (
            "com.apple.avconferenced",
            AutoDetectMode::Notify,
            DetectorAction::NotifyCall {
                slug: "facetime",
                label: "FaceTime",
            },
        ),
    ] {
        let mut d = Detector::new();
        let clients = [client(11, proc_name, true)];
        let _ = tick(&mut d, t0, 0, mode, &clients, idle_ctx());
        assert_eq!(
            tick(&mut d, t0, 2, mode, &clients, idle_ctx()),
            vec![expected],
            "{proc_name}"
        );
    }
}

#[test]
fn prompted_transitions_to_auto_on_mode_switch() {
    let (mut d, t0) = (Detector::new(), Instant::now());
    let zoom = [client(42, "Zoom.exe", false)];
    for s in [0, 2] {
        let _ = tick(&mut d, t0, s, AutoDetectMode::Notify, &zoom, idle_ctx());
    }
    assert!(d.prompt().is_some());
    assert_eq!(
        tick(&mut d, t0, 4, AutoDetectMode::Auto, &zoom, idle_ctx()),
        vec![DetectorAction::StartAutoRecording { slug: "zoom" }]
    );
}

#[test]
fn manual_start_from_banner_then_manual_stop_suppresses_same_call() {
    let (mut d, t0) = (Detector::new(), Instant::now());
    let zoom = [client(42, "Zoom.exe", false)];
    for s in [0, 2] {
        let _ = tick(&mut d, t0, s, AutoDetectMode::Notify, &zoom, idle_ctx());
    }
    assert!(d.prompt().is_some());

    d.on_manual_start();
    assert!(d.prompt().is_none());
    let manual_rec = TickContext {
        is_recording: true,
        is_auto_recording: false,
        ..idle_ctx()
    };
    assert!(tick(&mut d, t0, 4, AutoDetectMode::Notify, &zoom, manual_rec).is_empty());

    d.on_manual_stop();
    for s in [6, 8, 10, 12] {
        assert!(tick(&mut d, t0, s, AutoDetectMode::Notify, &zoom, idle_ctx()).is_empty());
        assert!(d.prompt().is_none());
    }
    for s in [14, 24, 26] {
        let active = if s < 26 { &[][..] } else { &zoom[..] };
        assert!(tick(&mut d, t0, s, AutoDetectMode::Notify, active, idle_ctx()).is_empty());
    }
    assert_eq!(
        tick(&mut d, t0, 28, AutoDetectMode::Notify, &zoom, idle_ctx()),
        vec![DetectorAction::NotifyCall {
            slug: "zoom",
            label: "Zoom",
        }]
    );
}

#[test]
fn conferencing_starts_and_stays_alive_without_microphone() {
    let (mut d, t0) = (Detector::new(), Instant::now());
    let zoom_listen = [client_state(42, "zoom", CaptureState::None, true)];

    assert!(tick(
        &mut d,
        t0,
        0,
        AutoDetectMode::Auto,
        &zoom_listen,
        idle_ctx()
    )
    .is_empty());
    assert_eq!(
        tick(
            &mut d,
            t0,
            2,
            AutoDetectMode::Auto,
            &zoom_listen,
            idle_ctx()
        ),
        vec![DetectorAction::StartAutoRecording { slug: "zoom" }]
    );
    for s in [10, 25, 40] {
        assert!(tick(
            &mut d,
            t0,
            s,
            AutoDetectMode::Auto,
            &zoom_listen,
            auto_rec_ctx()
        )
        .is_empty());
    }
    assert!(tick(&mut d, t0, 48, AutoDetectMode::Auto, &[], auto_rec_ctx()).is_empty());
    assert_eq!(
        tick(&mut d, t0, 50, AutoDetectMode::Auto, &[], auto_rec_ctx()),
        vec![DetectorAction::StopAutoRecording { slug: "zoom" }]
    );
}

#[test]
fn browser_and_messenger_handle_muted_calls_and_short_speech_without_youtube_false_positives() {
    let t0 = Instant::now();
    let youtube = [client_state(10, "chrome", CaptureState::None, true)];
    let idle_pachca = [client_state(12, "Pachca", CaptureState::None, true)];
    let mut d_media = Detector::new();
    for s in [0, 2, 4] {
        assert!(tick(
            &mut d_media,
            t0,
            s,
            AutoDetectMode::Auto,
            &youtube,
            idle_ctx()
        )
        .is_empty());
        assert!(tick(
            &mut d_media,
            t0,
            s,
            AutoDetectMode::Auto,
            &idle_pachca,
            idle_ctx()
        )
        .is_empty());
    }

    for (proc_name, cap, expected_slug) in [
        ("telegram-desktop", CaptureState::None, "telegram"),
        // Браузер с потоком захвата на паузе (corked) + звуком созвона стартует без речи.
        ("chrome", CaptureState::Paused, "chrome"),
    ] {
        let mut d = Detector::new();
        let cl = [client_state(10, proc_name, cap, true)];
        assert!(tick(&mut d, t0, 0, AutoDetectMode::Auto, &cl, idle_ctx()).is_empty());
        assert_eq!(
            tick(&mut d, t0, 2, AutoDetectMode::Auto, &cl, idle_ctx()),
            vec![DetectorAction::StartAutoRecording {
                slug: expected_slug
            }]
        );
    }

    // Короткая реплика 4 с в середине созвона запускает запись и далее удерживается по выводу звука.
    let mut d_short = Detector::new();
    let split_chrome = [
        client_state(10, "chrome", CaptureState::None, true),
        client_state(12, "chrome", CaptureState::Active, false),
    ];
    assert!(tick(
        &mut d_short,
        t0,
        0,
        AutoDetectMode::Auto,
        &split_chrome,
        idle_ctx()
    )
    .is_empty());
    assert_eq!(
        tick(
            &mut d_short,
            t0,
            2,
            AutoDetectMode::Auto,
            &split_chrome,
            idle_ctx()
        ),
        vec![DetectorAction::StartAutoRecording { slug: "chrome" }]
    );
    for s in [4, 20, 40] {
        assert!(tick(
            &mut d_short,
            t0,
            s,
            AutoDetectMode::Auto,
            &youtube,
            auto_rec_ctx()
        )
        .is_empty());
    }
    assert!(tick(
        &mut d_short,
        t0,
        64,
        AutoDetectMode::Auto,
        &[],
        auto_rec_ctx()
    )
    .is_empty());
    assert_eq!(
        tick(
            &mut d_short,
            t0,
            66,
            AutoDetectMode::Auto,
            &[],
            auto_rec_ctx()
        ),
        vec![DetectorAction::StopAutoRecording { slug: "chrome" }]
    );
}

#[test]
fn switching_auto_to_notify_disarms_auto_stop_without_prompting() {
    let (mut d, t0) = (Detector::new(), Instant::now());
    let zoom = [client(42, "Zoom.exe", false)];
    for s in [0, 2] {
        let _ = tick(&mut d, t0, s, AutoDetectMode::Auto, &zoom, idle_ctx());
    }

    // После смены режима на notify и сброса auto-флага запись считается ручной и не останавливается.
    let disarmed_rec = TickContext {
        is_recording: true,
        is_auto_recording: false,
        ..idle_ctx()
    };
    for s in [4, 20, 40] {
        assert!(tick(&mut d, t0, s, AutoDetectMode::Notify, &[], disarmed_rec).is_empty());
    }
    assert!(d.prompt().is_none());
}

#[test]
fn debounce_keeps_active_candidate_when_client_order_changes() {
    let (mut d, t0) = (Detector::new(), Instant::now());
    let zoom = client(1, "Zoom.exe", true);
    let meet = client(2, "chrome.exe", true);

    assert!(tick(
        &mut d,
        t0,
        0,
        AutoDetectMode::Auto,
        &[zoom.clone(), meet.clone()],
        idle_ctx()
    )
    .is_empty());
    assert_eq!(
        tick(
            &mut d,
            t0,
            2,
            AutoDetectMode::Auto,
            &[meet, zoom],
            idle_ctx()
        ),
        vec![DetectorAction::StartAutoRecording { slug: "zoom" }]
    );
}
