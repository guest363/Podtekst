use super::*;

use std::time::Duration;

use super::checkpoint::{pcm, CheckpointWriter};
use super::state::lifecycle;

fn stereo_16k_spec() -> hound::WavSpec {
    hound::WavSpec {
        channels: 2,
        sample_rate: 16000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    }
}

#[test]
fn checkpoint_flush_keeps_wav_readable() {
    use std::io::Write as _;

    let tmp = RecTempDir::new("checkpoint");
    let dir = tmp.path();
    let mic_path = dir.join("mic.f32");
    let sys_path = dir.join("sys.f32");
    let wav_path = dir.join("recording.wav");
    std::fs::write(&mic_path, raw_bytes(&[0.5, -0.5])).unwrap();
    std::fs::write(&sys_path, raw_bytes(&[0.25, -0.25])).unwrap();
    let mut checkpoint = CheckpointWriter {
        writer: hound::WavWriter::create(&wav_path, stereo_16k_spec()).unwrap(),
        mic_path: mic_path.clone(),
        sys_path: Some(sys_path.clone()),
        mic_offset: 0,
        sys_offset: 0,
        mic_pending: Vec::new(),
        sys_pending: Vec::new(),
        mix: false,
    };
    checkpoint.append_and_flush().unwrap();
    {
        let mut reader = hound::WavReader::open(&wav_path).unwrap();
        assert_eq!((reader.duration(), reader.spec().channels), (2, 2));
        let samples = reader
            .samples::<i16>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(samples, vec![16383, 8191, -16383, -8191]);
    }

    for (path, sample) in [(&mic_path, 0.75_f32), (&sys_path, 0.5_f32)] {
        std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(&sample.to_le_bytes())
            .unwrap();
    }
    checkpoint.append_and_flush().unwrap();
    let mut reader = hound::WavReader::open(&wav_path).unwrap();
    assert_eq!((reader.duration(), reader.samples::<i16>().count()), (3, 6));
}

#[test]
fn lifecycle_keeps_state_lock_free_during_work() {
    let state = Arc::new(Mutex::new(RecordingState::default()));
    let probe = state.clone();
    assert!(
        lifecycle(&state, |_st| probe.try_lock().is_ok()),
        "мьютекс состояния занят на время финализации"
    );
    assert!(state.lock().is_ok(), "состояние должно вернуться в мьютекс");
}

#[test]
fn recovers_tail_of_killed_recording() {
    let tmp = RecTempDir::new("recover");
    let dir = tmp.path();
    let mic = dir.join(".take.mic.f32");
    let sys = dir.join(".take.sys.f32");
    std::fs::write(&mic, raw_bytes(&[0.5, -0.5, 0.25])).unwrap();
    std::fs::write(&sys, raw_bytes(&[0.1, -0.1])).unwrap();
    // Чекпоинт успел записать только первый сэмпл — сырьё полнее.
    {
        let mut stale = hound::WavWriter::create(dir.join("take.wav"), stereo_16k_spec()).unwrap();
        stale.write_sample(0i16).unwrap();
        stale.write_sample(0i16).unwrap();
        stale.finalize().unwrap();
    }

    assert_eq!(recover_interrupted(dir, Duration::ZERO), 1);
    assert!(
        !mic.exists() && !sys.exists(),
        "сырьё удаляется после успеха"
    );

    let mut reader = hound::WavReader::open(dir.join("take.wav")).unwrap();
    assert_eq!(reader.spec().channels, 2);
    let samples: Vec<i16> = reader.samples::<i16>().collect::<Result<_, _>>().unwrap();
    // Три кадра: микрофон длиннее, системный канал добит нулями.
    assert_eq!(samples.len(), 6, "кадры: {samples:?}");
    assert_eq!((samples[0], samples[5]), (pcm(0.5), 0));
}

#[test]
fn fresh_raw_files_are_not_recovered() {
    let tmp = RecTempDir::new("recover-fresh");
    let mic = tmp.path().join(".live.mic.f32");
    std::fs::write(&mic, raw_bytes(&[0.5])).unwrap();
    assert_eq!(recover_interrupted(tmp.path(), Duration::from_secs(15)), 0);
    assert!(mic.exists(), "свежее сырьё может принадлежать живой записи");
}
