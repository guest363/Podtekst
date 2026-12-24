use super::media::symphonia_media_info;
use super::symphonia::decode_symphonia_channels;
use super::*;

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mr-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn has_ffmpeg() -> bool {
    std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok()
}

#[test]
fn wav_range_reads_only_requested_slice() {
    let dir = TempDir::new("wav-range");
    let path = dir.0.join("stereo.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for i in 0..16_000 * 2 {
        let left = ((i % 1000) + 1) as i16;
        writer.write_sample(left).unwrap();
        writer.write_sample(-left).unwrap();
    }
    writer.finalize().unwrap();

    let left = decode_wav_range_16k(&path, 0.5, 1.0, Some(0)).expect("левый канал");
    let right = decode_wav_range_16k(&path, 0.5, 1.0, Some(1)).expect("правый канал");
    assert_eq!(left.len(), 8_000);
    assert_eq!(right.len(), 8_000);
    assert!((left[0] * 32_768.0 - 1.0).abs() < 1e-3);
    assert!((left[0] + right[0]).abs() < 1e-9);
    assert!(decode_wav_range_16k(&path, 5.0, 6.0, None).is_err());
}

/// Диктофонные WAV пишутся в IMA ADPCM, который hound не открывает:
/// has_audio_track должен решать через symphonia-зонд, декодер — нативно.
#[test]
fn adpcm_wav_has_audio_and_decodes() {
    let dir = TempDir::new("adpcm");
    let path = dir.0.join("adpcm.wav");
    let (block_align, samples_per_block, blocks) = (512u16, 1017u16, 3u16);
    let le16 = |v: &mut Vec<u8>, x: u16| v.extend_from_slice(&x.to_le_bytes());
    let le32 = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_le_bytes());
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    le32(
        &mut wav,
        4 + 8 + 20 + 8 + block_align as u32 * blocks as u32,
    );
    wav.extend_from_slice(b"WAVEfmt ");
    le32(&mut wav, 20);
    le16(&mut wav, 0x0011); // WAVE_FORMAT_IMA_ADPCM
    le16(&mut wav, 1);
    le32(&mut wav, 22_050);
    le32(
        &mut wav,
        22_050 * u32::from(block_align) / u32::from(samples_per_block),
    );
    le16(&mut wav, block_align);
    le16(&mut wav, 4);
    le16(&mut wav, 2);
    le16(&mut wav, samples_per_block);
    wav.extend_from_slice(b"data");
    le32(&mut wav, u32::from(block_align) * u32::from(blocks));
    for _ in 0..blocks {
        le16(&mut wav, 1000);
        wav.push(0);
        wav.push(20);
        wav.extend(vec![0x77; block_align as usize - 4]);
    }
    std::fs::write(&path, &wav).unwrap();

    assert!(has_audio_track(&path), "ADPCM WAV признан без аудио");
    let (dur, ch, _) = media_info(&path).expect("длительность ADPCM WAV");
    assert!(
        dur > 0.1 && ch == 1,
        "ожидалась длительность >0.1 с и 1 канал, получено {dur}, {ch}"
    );
    assert!(symphonia_media_info(&path, true).is_some());
    let chans = decode_to_channels_16k(&path).expect("декодирование IMA ADPCM");
    assert_eq!(chans.len(), 1);
    let n = chans[0].len();
    let expected = blocks as usize * samples_per_block as usize * 16_000 / 22_050;
    assert!(
        (expected * 9 / 10..=expected * 11 / 10).contains(&n),
        "ожидалось ~{expected} сэмплов @16кГц, получено {n}"
    );
    assert!(
        chans[0].iter().any(|&x| x > 0.5),
        "декодер выдал тишину вместо нарастающего тона"
    );
}

/// Видео требует ffmpeg-извлечения: MKV symphonia не берёт, `auto` — берёт.
/// Пропускается без ffmpeg в PATH (как onnx_real без моделей).
#[test]
fn video_needs_ffmpeg_fallback() {
    if !has_ffmpeg() {
        return;
    }
    let dir = TempDir::new("av");
    let mkv = dir.0.join("probe.mkv");
    let mkv_mp4 = dir.0.join("probe.mp4");
    // 1 с тона + 64x64 видео; mpeg4/aac — всегда встроенные кодировщики ffmpeg.
    for out in [&mkv, &mkv_mp4] {
        let st = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=64x64:d=1:r=5",
                "-c:v",
                "mpeg4",
                "-c:a",
                "aac",
                "-shortest",
                &out.to_string_lossy(),
            ])
            .status();
        if st.map(|s| s.success()).unwrap_or(false) {
            let chans = decode_to_channels_16k_auto(out)
                .expect("auto-декодер обязан взять видео через ffmpeg");
            let n = chans.iter().map(|c| c.len()).max().unwrap_or(0);
            assert!(
                (15_000..=17_500).contains(&n),
                "ожидалась ~1 с @16кГц, получено {n}"
            );
            assert!(
                chans.iter().any(|c| c.iter().any(|&x| x.abs() > 0.01)),
                "тишина вместо тона 440 Гц"
            );
        }
    }
    assert!(
        decode_to_channels_16k(&mkv).is_err(),
        "symphonia не должен брать MKV напрямую"
    );
}

#[test]
fn video_without_audio_detected_cleanly() {
    if !has_ffmpeg() {
        return;
    }
    let dir = TempDir::new("no-audio");
    let no_audio_mp4 = dir.0.join("no_audio.mp4");
    let with_audio_mp4 = dir.0.join("with_audio.mp4");

    let ok_no = std::process::Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=1:size=64x64:rate=10",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(&no_audio_mp4)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    let ok_with = std::process::Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=1:size=64x64:rate=10",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(&with_audio_mp4)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if ok_no && ok_with {
        assert!(!has_audio_track(&no_audio_mp4));
        assert!(has_audio_track(&with_audio_mp4));

        let err = decode_to_channels_16k_auto(&no_audio_mp4).unwrap_err();
        assert_eq!(err.to_string(), "Файл не содержит аудиодорожки");
    }
}

#[test]
fn float_wav_sanitizes_non_finite_samples() {
    let dir = TempDir::new("decode-nan");
    let wav = dir.0.join("nan.wav");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
    for s in [0.25f32, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.5] {
        writer.write_sample(s).unwrap();
    }
    writer.finalize().unwrap();

    let full = decode_to_channels_16k(&wav).unwrap();
    assert!(full[0].iter().all(|s| s.is_finite()));
    assert_eq!(full[0][1], 0.0);
    assert_eq!(full[0][2], 0.0);

    let range = decode_wav_range_16k(&wav, 0.0, 0.01, Some(0)).unwrap();
    assert!(range.iter().all(|s| s.is_finite()));
    assert_eq!(range[1], 0.0);
}

#[test]
fn compressed_range_decode_hits_target_window_without_resetting_to_start() {
    if !has_ffmpeg() {
        return;
    }
    let dir = TempDir::new("range-dec");
    // 0..1.5s тихо, 1.5..2.8s тон 0.6 в ch0 / тишина в ch1, 2.8..4.0s тихо:
    // если seek сбросится в 0, окно 1.7..2.6 получит тишину вместо сигнала.
    let src_wav = dir.0.join("fixture.wav");
    let n_total = 48_000 * 4;
    let mut ch0 = vec![0.005f32; n_total];
    let mut ch1 = vec![0.005f32; n_total];
    for (i, sample) in ch0
        .iter_mut()
        .enumerate()
        .take(48_000 * 28 / 10)
        .skip(48_000 * 15 / 10)
    {
        *sample = 0.6 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin();
    }
    for (i, sample) in ch1
        .iter_mut()
        .enumerate()
        .take(48_000 * 28 / 10)
        .skip(48_000 * 15 / 10)
    {
        *sample = 0.02 * (2.0 * std::f32::consts::PI * 880.0 * i as f32 / 48_000.0).sin();
    }
    crate::write_stereo_wav(&src_wav, &ch0, &ch1, 48_000).unwrap();

    let rms = |s: &[f32]| -> f64 {
        (s.iter().map(|&x| (x * x) as f64).sum::<f64>() / s.len().max(1) as f64).sqrt()
    };

    for (name, codec) in [
        ("sample.mp3", "libmp3lame"),
        ("sample.ogg", "libopus"),
        ("sample.flac", "flac"),
        ("sample.m4a", "aac"),
    ] {
        let path = dir.0.join(name);
        let ok = std::process::Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-y", "-i"])
            .arg(&src_wav)
            .args(["-c:a", codec])
            .arg(&path)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            continue;
        }
        let tone = decode_range_16k(&path, 1.7, 2.6).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(tone.len(), 2, "{name}: ожидалось стерео");
        assert!(
            (13_500..=15_200).contains(&tone[0].len()),
            "{name}: ожидалось ~0.9с @16кГц, получено {}",
            tone[0].len()
        );
        assert!(
            rms(&tone[0]) > 0.25,
            "{name}: ожидался тон в 1.7..2.6, rms0={:.4}",
            rms(&tone[0])
        );
        assert!(
            rms(&tone[1]) < 0.05,
            "{name}: утечка канала, rms1={:.4}",
            rms(&tone[1])
        );

        let quiet = decode_range_16k(&path, 0.2, 1.0).unwrap();
        assert!(
            rms(&quiet[0]) < 0.03,
            "{name}: ожидалась тишина в 0.2..1.0, rms0={:.4}",
            rms(&quiet[0])
        );

        let (no_seek, _, _) = decode_symphonia_channels(&path, Some((1.7, 2.6)), true).unwrap();
        assert!(
            rms(&no_seek[0]) > 0.25,
            "{name}: fallback без seek потерял окно, rms0={:.4}",
            rms(&no_seek[0])
        );

        assert!(decode_range_16k(&path, 10.0, 11.0).is_err());
        assert!(decode_range_16k(&path, 2.0, 2.0).is_err());
    }
}
