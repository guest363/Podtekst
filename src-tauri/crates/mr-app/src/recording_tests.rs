use super::*;

use std::time::Duration;

use super::finalize::{finalize_tracks, recover_after_finalize_failure};
use crate::tests::TempDataDir;

#[test]
fn unique_media_path_covers_free_suffixes_extensionless_and_fallback() {
    let tmp = RecTempDir::new("unique");
    let dir = tmp.path();

    let free = unique_media_path(dir, "clip.wav");
    assert_eq!(free, dir.join("clip.wav"));
    std::fs::write(&free, b"").unwrap();

    let second = unique_media_path(dir, "clip.wav");
    assert_eq!(second, dir.join("clip (2).wav"));
    std::fs::write(&second, b"").unwrap();
    assert_eq!(unique_media_path(dir, "clip.wav"), dir.join("clip (3).wav"));

    std::fs::write(dir.join("take"), b"").unwrap();
    assert_eq!(unique_media_path(dir, "take"), dir.join("take (2)"));

    for i in 3..1000 {
        std::fs::write(dir.join(format!("clip ({i}).wav")), b"").unwrap();
    }
    let fallback_a = unique_media_path(dir, "clip.wav");
    assert!(fallback_a != free && !fallback_a.exists());
    std::fs::write(&fallback_a, b"").unwrap();
    let fallback_b = unique_media_path(dir, "clip.wav");
    assert!(fallback_b != fallback_a && !fallback_b.exists());

    #[cfg(unix)]
    {
        let link = dir.join("dangling.wav");
        std::os::unix::fs::symlink(dir.join("missing-target.wav"), &link).unwrap();
        assert_eq!(
            unique_media_path(dir, "dangling.wav"),
            dir.join("dangling (2).wav")
        );
    }
}

#[test]
fn finalize_read_error_preserves_raw_files_and_recovers_immediately() {
    let tmp = RecTempDir::new("finalize-rec");
    let dir = tmp.path();

    let mic_empty = dir.join(".empty.mic.f32");
    std::fs::write(&mic_empty, b"").unwrap();
    let missing_sys = dir.join(".empty.sys.f32");
    assert!(finalize_tracks(
        Some(&mic_empty),
        Some(&missing_sys),
        0.0,
        &dir.join("empty.wav"),
        "split"
    )
    .is_err());
    assert!(
        mic_empty.exists(),
        "при ошибке чтения сырьё должно остаться на месте"
    );

    assert!(finalize_tracks(Some(&mic_empty), None, 0.0, &dir.join("empty.wav"), "mix").is_err());
    assert!(
        !mic_empty.exists(),
        "при нуле сэмплов без ошибок пустое сырьё удаляется"
    );

    let out_ok = dir.join("rec.wav");
    let (mic_raw, sys_raw) = (dir.join(".rec.mic.f32"), dir.join(".rec.sys.f32"));
    std::fs::write(&mic_raw, raw_bytes(&[0.5, -0.5])).unwrap();
    std::fs::write(&sys_raw, raw_bytes(&[0.25])).unwrap();
    let warn = recover_after_finalize_failure(&out_ok, "split", Some(false), "disk full").unwrap();
    assert!(
        warn.contains("disk full") && out_ok.is_file() && !mic_raw.exists() && !sys_raw.exists()
    );

    let mix_out = dir.join("mix.wav");
    let (mix_mic, mix_sys) = (dir.join(".mix.mic.f32"), dir.join(".mix.sys.f32"));
    std::fs::write(&mix_out, b"checkpoint").unwrap();
    std::fs::write(&mix_mic, raw_bytes(&[0.5])).unwrap();
    std::fs::write(&mix_sys, raw_bytes(&[0.25])).unwrap();
    let (msg, remove_owned) =
        recover_after_finalize_failure(&mix_out, "mix", Some(false), "io err").unwrap_err();
    assert!(msg.contains("сырые дорожки сохранены"));
    assert!(
        !remove_owned,
        "существующий WAV чекпоинта не снимается с owned"
    );
    assert!(mix_mic.exists() && mix_sys.exists());

    let (_, remove_absent) =
        recover_after_finalize_failure(&dir.join("absent.wav"), "split", Some(true), "io err")
            .unwrap_err();
    assert!(remove_absent);

    let clean_mic = dir.join(".clean.mic.f32");
    std::fs::write(&clean_mic, raw_bytes(&[0.25])).unwrap();
    let clean_out = dir.join("clean.wav");
    finalize_tracks(Some(&clean_mic), None, 0.0, &clean_out, "mix").unwrap();
    assert!(
        clean_out.is_file()
            && !dir.join(".clean.tmp.wav").exists()
            && !dir.join("clean.tmp.wav").exists()
    );

    let broken_dir = dir.join("broken_only");
    std::fs::create_dir_all(broken_dir.join(".broken.mic.f32")).unwrap();
    assert_eq!(recover_interrupted(&broken_dir, Duration::ZERO), 0);
}

fn sorted_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    names
}

#[test]
fn stop_without_capture_renames_wav_by_interval_and_resets_state() {
    let (_env, save) = TempDataDir::new("rec-stop").with_save_dir("Recordings");
    let started = now_secs().saturating_sub(100);
    let wav = save.join(recording_name(started, None));
    mr_audio::write_mono_wav(&wav, &[0.25, -0.25], 16000).unwrap();
    let bytes_before = std::fs::read(&wav).unwrap();
    let mut st = RecordingState {
        is_recording: true,
        start_time: started,
        current_file: Some(wav.to_string_lossy().to_string()),
        mode: "mix".to_string(),
        session_id: Some("sess-1".to_string()),
        ..RecordingState::default()
    };

    let s = stop_recording_inner(&mut st, false);

    assert_eq!(s["ok"].as_bool(), Some(true));
    assert_eq!(s["is_video"].as_bool(), Some(false));
    assert_eq!(s["mic_missing"].as_bool(), Some(false));
    let elapsed = s["elapsed_sec"].as_u64().unwrap();
    assert!(elapsed >= 100, "elapsed_sec={elapsed}");
    let final_name = recording_name(started, Some(started + elapsed));
    assert_eq!(s["filename"].as_str(), Some(final_name.as_str()));
    let final_path = save.join(&final_name);
    assert_eq!(
        s["file"].as_str(),
        Some(final_path.to_string_lossy().as_ref())
    );
    let mut keys: Vec<&str> = s.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "elapsed_sec",
            "file",
            "filename",
            "is_video",
            "mic_missing",
            "ok"
        ],
        "без захвата в ответе нет пиков тишины"
    );
    assert!(!st.is_recording);
    assert_eq!(st.session_id, None);
    assert_eq!(
        st.current_file.as_deref(),
        Some(final_path.to_string_lossy().as_ref())
    );
    assert!(!wav.exists(), "стартовый файл переименован");
    assert_eq!(std::fs::read(&final_path).unwrap(), bytes_before);
}

#[test]
fn stop_with_active_checkpoint_keeps_wav_readable() {
    let (_env, save) = TempDataDir::new("rec-stop-checkpoint").with_save_dir("Recordings");
    let started = now_secs().saturating_sub(60);
    let wav = save.join(recording_name(started, None));
    let mic_raw = save.join(".checkpoint-source.mic.f32");
    let checkpoint = super::checkpoint::WavCheckpoint::start(&wav, mic_raw, None, true).unwrap();
    let mut st = RecordingState {
        is_recording: true,
        start_time: started,
        current_file: Some(wav.to_string_lossy().to_string()),
        mode: "mix".to_string(),
        checkpoint: Some(checkpoint),
        session_id: Some("sess-2".to_string()),
        ..RecordingState::default()
    };

    let s = stop_recording_inner(&mut st, true);

    assert_eq!(s["ok"].as_bool(), Some(true));
    let elapsed = s["elapsed_sec"].as_u64().unwrap();
    let final_path = save.join(recording_name(started, Some(started + elapsed)));
    let reader = hound::WavReader::open(&final_path).unwrap();
    assert_eq!(reader.spec().sample_rate, 16000);
    assert_eq!(reader.spec().channels, 1);
}

#[test]
fn stop_without_active_recording_is_rejected() {
    let (_env, _) = TempDataDir::new("rec-stop-idle").with_save_dir("Recordings");
    let mut st = RecordingState::default();

    let s = stop_recording_inner(&mut st, false);

    assert_eq!(s["ok"].as_bool(), Some(false));
    assert_eq!(s["error"].as_str(), Some("Запись не активна"));
    assert!(!st.is_recording);
    assert_eq!(st.session_id, None);
    assert_eq!(st.current_file, None);
}

#[test]
fn fake_second_start_is_rejected_and_keeps_first_recording() {
    let (mut env, save) = TempDataDir::new("rec-double-start").with_save_dir("Recordings");
    env.set_var("MR_FAKE_CAPTURE", "1");
    let mut st = RecordingState::default();

    let first = start_recording_inner(&mut st, "mix", false);

    assert_eq!(first["ok"].as_bool(), Some(true));
    assert!(st.is_recording);
    assert_eq!(st.mode, "mix");
    let file = st.current_file.clone().unwrap();
    assert_eq!(first["file"].as_str(), Some(file.as_str()));
    assert!(first["filename"].as_str().is_some());
    let bytes = std::fs::read(&file).unwrap();
    let entries_before = sorted_names(&save);
    let (session_before, started_before, mode_before) =
        (st.session_id.clone(), st.start_time, st.mode.clone());

    let second = start_recording_inner(&mut st, "mix", false);

    assert_eq!(second["ok"].as_bool(), Some(false));
    assert_eq!(second["error"].as_str(), Some("Запись уже идёт"));
    assert!(st.is_recording);
    assert_eq!(st.session_id, session_before);
    assert_eq!(st.current_file.as_deref(), Some(file.as_str()));
    assert_eq!(st.start_time, started_before);
    assert_eq!(st.mode, mode_before);
    assert!(st.warnings.is_empty());
    assert_eq!(sorted_names(&save), entries_before);
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
}

#[test]
fn fake_start_into_unusable_save_dir_still_reports_ok() {
    let mut env = TempDataDir::new("rec-broken-save");
    let blocker = env.path().join("blocker");
    std::fs::write(&blocker, b"").unwrap();
    std::fs::write(
        env.path().join("config.json"),
        serde_json::to_vec(&serde_json::json!({"save_dir": blocker})).unwrap(),
    )
    .unwrap();
    env.set_var("MR_FAKE_CAPTURE", "1");
    let mut st = RecordingState::default();

    let r = start_recording_inner(&mut st, "mix", false);

    assert_eq!(
        r["ok"].as_bool(),
        Some(true),
        "фейк-старт не проверяет запись файла"
    );
    assert!(st.is_recording);
    assert_eq!(st.mode, "mix");
    let reported = r["file"].as_str().unwrap();
    assert!(!Path::new(reported).exists(), "файл записи не создан");
    assert!(blocker.is_file() && blocker.metadata().unwrap().len() == 0);
}
