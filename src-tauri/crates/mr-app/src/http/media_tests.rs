use super::*;

fn info() -> WavInfo {
    WavInfo {
        audio_format: 1,
        channels: 2,
        rate: 16000,
        bits: 16,
        data_offset: 44,
        data_len: 64000,
    }
}

#[test]
fn wav_header_roundtrip() {
    let i = info();
    let h = wav_header_bytes(&i, 64000);
    assert_eq!(h.len(), 44);
    let parsed = parse_wav_header(&h).expect("синтезированный заголовок обязан парситься");
    assert_eq!((parsed.channels, parsed.rate, parsed.bits), (2, 16000, 16));
    assert_eq!(parsed.data_offset, 44);
    assert_eq!(parsed.data_len, 64000);
}

#[test]
fn wav_header_rejects_garbage() {
    assert!(parse_wav_header(b"").is_none());
    assert!(parse_wav_header(b"RIFX....WAVEfmt ").is_none());
}

#[test]
fn snippet_channel_is_isolated_and_mono() {
    let info = info();
    let pcm: Vec<u8> = [100i16, 200, 300, 400]
        .iter()
        .flat_map(|x| x.to_le_bytes())
        .collect();
    let body = mono_channel_snippet(&info, &pcm, 0).expect("канал 0");
    let parsed = parse_wav_header(&body[..44]).expect("заголовок");
    assert_eq!(parsed.channels, 1);
    assert_eq!(parsed.data_len, 4);
    let expected = [pcm[0], pcm[1], pcm[4], pcm[5]];
    assert_eq!(&body[44..], &expected[..]);
    assert!(mono_channel_snippet(&info, &pcm, 2).is_none());
}

/// Потолок в байтах: 300 с при 96 кГц/8 каналах/24 бит — это ~690 МБ,
/// поэтому фрагмент такого файла не аллоцируем вовсе.
#[test]
fn huge_snippet_is_rejected_without_allocation() {
    let dir = std::env::temp_dir().join(format!("mr-snip-big-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let wav = dir.join("big.wav");
    let info = WavInfo {
        audio_format: 1,
        channels: 8,
        rate: 96_000,
        bits: 24,
        data_offset: 44,
        data_len: 96_000 * 8 * 3 * 300,
    };
    let bytes = wav_header_bytes(&info, info.data_len as u32);
    std::fs::write(&wav, &bytes).unwrap();
    // Разреженный файл: 690 МБ на диске не нужны, метаданные настоящие.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&wav)
        .unwrap()
        .set_len(44 + info.data_len)
        .unwrap();
    assert!(build_wav_snippet(&wav, 0.0, 300.0, None).is_none());

    let exotic = WavInfo {
        channels: 32,
        ..info
    };
    let mut header = wav_header_bytes(&exotic, 1024);
    header.resize(44 + 1024, 0);
    std::fs::write(&wav, &header).unwrap();
    assert!(build_wav_snippet(&wav, 0.0, 0.1, None).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parse_byte_range_rfc7233() {
    assert_eq!(parse_byte_range("bytes=0-9", 100), Some((0, 9)));
    assert_eq!(parse_byte_range("bytes=10-20", 100), Some((10, 20)));
    assert_eq!(parse_byte_range("bytes=50-200", 100), Some((50, 99)));

    assert_eq!(parse_byte_range("bytes=50-", 100), Some((50, 99)));

    assert_eq!(parse_byte_range("bytes=-20", 100), Some((80, 99)));
    assert_eq!(parse_byte_range("bytes=-150", 100), Some((0, 99)));

    assert_eq!(parse_byte_range("bytes=-0", 100), None);
    assert_eq!(parse_byte_range("bytes=100-", 100), None);
    assert_eq!(parse_byte_range("bytes=150-200", 100), None);
    assert_eq!(parse_byte_range("bytes=50-40", 100), None);
    assert_eq!(parse_byte_range("invalid", 100), None);
    assert_eq!(parse_byte_range("bytes=0-10", 0), None);
    assert_eq!(parse_byte_range("bytes=0-9,20-29", 100), None);
}

#[test]
fn snippet_builder_cuts_mono_wav() {
    let dir = std::env::temp_dir().join(format!("mr-snip-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let wav = dir.join("s.wav");
    let zeros = vec![0.0f32; 16000 * 2];
    mr_audio::write_stereo_wav(&wav, &zeros, &zeros, 16000).unwrap();
    let body = build_wav_snippet(&wav, 0.0, 1.0, Some(0)).expect("моно-фрагмент");
    let parsed = parse_wav_header(&body[..44.min(body.len())]).expect("заголовок");
    assert_eq!(parsed.channels, 1);
    assert_eq!(parsed.data_len, 16000 * 2);
    assert_eq!(&body[0..4], b"RIFF");
    assert!(build_wav_snippet(&wav, 1.0, 1.0, None).is_none());
    assert!(build_wav_snippet(&wav, -1.0, 1.0, None).is_none());
    let mono = dir.join("m.wav");
    mr_audio::write_mono_wav(&mono, &zeros, 16000).unwrap();
    let body = build_wav_snippet(&mono, 0.0, 1.0, Some(1)).expect("фолбэк на моно");
    assert_eq!(
        parse_wav_header(&body[..44]).expect("заголовок").channels,
        1
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn snippet_builder_decodes_mp3_and_isolates_channel() {
    if std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_err()
    {
        return;
    }
    let dir = std::env::temp_dir().join(format!("mr-snip-mp3-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let wav = dir.join("src.wav");
    let n = 48_000 * 3;
    let mut ch0 = vec![0.0f32; n];
    let ch1 = vec![0.005f32; n];
    for (i, s) in ch0.iter_mut().enumerate().skip(48_000 * 15 / 10) {
        *s = 0.5 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin();
    }
    mr_audio::write_stereo_wav(&wav, &ch0, &ch1, 48_000).unwrap();
    let mp3 = dir.join("sample.mp3");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-i"])
        .arg(&wav)
        .args(["-c:a", "libmp3lame"])
        .arg(&mp3)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        let body = build_wav_snippet(&mp3, 1.6, 2.6, Some(0)).expect("MP3-сниппет канала 0");
        let hdr = parse_wav_header(&body[..44]).expect("WAV-заголовок");
        assert_eq!(hdr.channels, 1);
        assert_eq!(hdr.rate, 16_000);
        assert!(
            (30_000..=34_000).contains(&hdr.data_len),
            "ожидалось ~1 с @16кГц моно, получено {} байт",
            hdr.data_len
        );
        assert!(build_wav_snippet(&mp3, 20.0, 21.0, None).is_none());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn non_pcm_wav_is_transcoded_to_cached_pcm16_for_playback() {
    let dir = std::env::temp_dir().join(format!("mr-play-wav-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let pcm_wav = dir.join("pcm.wav");
    let samples = vec![0.25f32; 1600];
    mr_audio::write_mono_wav(&pcm_wav, &samples, 16_000).unwrap();
    assert!(is_browser_pcm_wav(&pcm_wav));
    assert_eq!(playable_wav_path(&pcm_wav), pcm_wav);

    let float_wav = dir.join("float.wav");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(&float_wav, spec).unwrap();
    for &s in &samples {
        w.write_sample(s).unwrap();
    }
    w.finalize().unwrap();
    assert!(!is_browser_pcm_wav(&float_wav));

    let cache_dir = dir.join("audio_cache");
    let cached = playable_wav_path_in(&float_wav, &cache_dir);
    assert_ne!(cached, float_wav);
    assert!(is_browser_pcm_wav(&cached));
    assert_eq!(playable_wav_path_in(&float_wav, &cache_dir), cached);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn playable_wav_path_singleflight_decodes_once_under_contention() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc};

    let dir = std::env::temp_dir().join(format!("mr-play-wav-sf-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let float_wav = dir.join("float.wav");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(&float_wav, spec).unwrap();
    for _ in 0..1600 {
        w.write_sample(0.25f32).unwrap();
    }
    w.finalize().unwrap();

    let cache_dir = dir.join("audio_cache");
    let expected_cache = cached_wav_path(&float_wav, &cache_dir).unwrap();
    let probe = cache_key_lock(&expected_cache);

    let decode_calls = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let p1 = float_wav.clone();
    let c1 = cache_dir.clone();
    let calls1 = Arc::clone(&decode_calls);
    let t1 = std::thread::spawn(move || {
        playable_wav_path_with(&p1, &c1, |src| {
            calls1.fetch_add(1, Ordering::SeqCst);
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            mr_audio::decode::decode_to_channels_16k_auto(src)
        })
    });

    entered_rx.recv().unwrap();

    let p2 = float_wav.clone();
    let c2 = cache_dir.clone();
    let calls2 = Arc::clone(&decode_calls);
    let t2 = std::thread::spawn(move || {
        playable_wav_path_with(&p2, &c2, |src| {
            calls2.fetch_add(1, Ordering::SeqCst);
            mr_audio::decode::decode_to_channels_16k_auto(src)
        })
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while Arc::strong_count(&probe) < 3 {
        assert!(
            std::time::Instant::now() < deadline,
            "второй поток не дошёл до singleflight-блокировки"
        );
        std::thread::yield_now();
    }
    release_tx.send(()).unwrap();

    let r1 = t1.join().unwrap();
    let r2 = t2.join().unwrap();
    assert_eq!(r1, expected_cache);
    assert_eq!(r2, expected_cache);
    assert_eq!(decode_calls.load(Ordering::SeqCst), 1);
    assert!(is_browser_pcm_wav(&expected_cache));

    let _ = std::fs::remove_dir_all(&dir);
}
