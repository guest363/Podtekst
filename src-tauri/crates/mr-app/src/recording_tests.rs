use super::*;

use std::time::Duration;

use super::finalize::{finalize_tracks, recover_after_finalize_failure};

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
