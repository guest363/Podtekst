use std::io::Read;
use std::path::Path;
use std::time::Duration;

use super::checkpoint::pcm;

const RECOVER_CHUNK: usize = 64 * 1024;

/// Хвост убитой записи: сырые `.mic.f32`/`.sys.f32` — единственные полные
/// данные (чекпоинт WAV отстаёт до 30 с), поэтому на старте собираем WAV
/// из сырья и только после успеха удаляем его.
pub(crate) fn recover_interrupted(dir: &Path, min_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut recovered = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = name
            .strip_prefix('.')
            .and_then(|n| n.strip_suffix(".mic.f32"))
        else {
            continue;
        };
        if older_than(&path, min_age) {
            match recover_one(dir, stem) {
                Ok(frames) if frames > 0 => recovered += 1,
                Ok(_) => {}
                Err(e) => {
                    let token = crate::logging::file_token(&path);
                    log::warn!(
                        target: "recording",
                        path = token.as_str(),
                        error = e.as_str();
                        "ev=recording.recover_failed"
                    );
                    crate::note!("Не удалось восстановить запись {token}: {e}");
                }
            }
        }
    }
    recovered
}

fn older_than(path: &Path, age: Duration) -> bool {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .map(|modified| modified.elapsed().unwrap_or_default() >= age)
        .unwrap_or(true)
}

pub(super) fn recover_one(dir: &Path, stem: &str) -> Result<u64, String> {
    let mic_path = dir.join(format!(".{stem}.mic.f32"));
    let sys_path = dir.join(format!(".{stem}.sys.f32"));
    let has_sys = sys_path.is_file();
    let mix = std::fs::read_to_string(dir.join(format!(".{stem}.mode")))
        .map(|mode| mode.trim() == "mix")
        .unwrap_or(false);
    let out = dir.join(format!("{stem}.wav"));
    // shortcut: имя остаётся стартовым (без времени окончания) — досчитать его
    // из числа сэмплов можно, когда появится спрос на точное имя.
    let tmp = dir.join(format!(".{stem}.recover.wav"));
    let spec = hound::WavSpec {
        channels: if mix || !has_sys { 1 } else { 2 },
        sample_rate: 16000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&tmp, spec).map_err(|e| e.to_string())?;
    let mut mic = std::io::BufReader::new(
        std::fs::File::open(&mic_path).map_err(|e| format!("микрофон: {e}"))?,
    );
    let mut sys = if has_sys {
        Some(std::io::BufReader::new(
            std::fs::File::open(&sys_path).map_err(|e| format!("система: {e}"))?,
        ))
    } else {
        None
    };
    let mut mic_block = Block::default();
    let mut sys_block = Block::default();
    let mut frames = 0u64;
    loop {
        let mic_count = mic_block.read(&mut mic)?;
        let sys_count = match sys.as_mut() {
            Some(reader) => sys_block.read(reader)?,
            None => 0,
        };
        let count = mic_count.max(sys_count);
        if count == 0 {
            break;
        }
        let mic_live = mic_block
            .samples
            .iter()
            .fold(0.0f32, |a, &s| a.max(s.abs()))
            >= 1e-5;
        let sys_live = has_sys
            && sys_block
                .samples
                .iter()
                .fold(0.0f32, |a, &s| a.max(s.abs()))
                >= 1e-5;
        for index in 0..count {
            let mic_sample = mic_block.samples.get(index).copied().unwrap_or(0.0);
            let sys_sample = if has_sys {
                sys_block.samples.get(index).copied().unwrap_or(0.0)
            } else {
                0.0
            };
            if mix {
                let sample = match (mic_live, sys_live) {
                    (true, true) => (mic_sample + sys_sample) * 0.5,
                    (false, true) => sys_sample,
                    _ => mic_sample,
                };
                writer
                    .write_sample(pcm(sample))
                    .map_err(|e| e.to_string())?;
            } else {
                writer
                    .write_sample(pcm(mic_sample))
                    .map_err(|e| e.to_string())?;
                if has_sys {
                    writer
                        .write_sample(pcm(sys_sample))
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        frames += count as u64;
    }
    let finished = writer.finalize().map_err(|e| e.to_string());
    if let Err(e) = finished {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if frames == 0 {
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(&mic_path);
        let _ = std::fs::remove_file(&sys_path);
        let _ = std::fs::remove_file(dir.join(format!(".{stem}.mode")));
        return Ok(0);
    }
    if std::fs::rename(&tmp, &out).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return Err("не удалось заменить WAV".to_string());
    }
    crate::note!("Восстановлен хвост прерванной записи: {} с", frames / 16000);
    let _ = std::fs::remove_file(&mic_path);
    let _ = std::fs::remove_file(&sys_path);
    let _ = std::fs::remove_file(dir.join(format!(".{stem}.mode")));
    Ok(frames)
}

#[derive(Default)]
struct Block {
    bytes: Vec<u8>,
    samples: Vec<f32>,
}

impl Block {
    fn read(&mut self, reader: &mut impl Read) -> Result<usize, String> {
        self.bytes.resize(RECOVER_CHUNK * 4, 0);
        let mut filled = 0;
        while filled < self.bytes.len() {
            let read = reader
                .read(&mut self.bytes[filled..])
                .map_err(|e| e.to_string())?;
            if read == 0 {
                break;
            }
            filled += read;
        }
        let complete = filled / 4 * 4;
        self.samples.clear();
        self.samples.extend(
            self.bytes[..complete]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|chunk| f32::from_le_bytes(*chunk)),
        );
        Ok(complete / 4)
    }
}
