//! Декодирование любых аудио/видео-контейнеров в 16 кГц float32 (чистый Rust, `symphonia`).
//! Заменяет внешний `ffmpeg` для Drag & Drop расшифровки (MP3, M4A, OGG, FLAC, WAV, MP4…).

use std::path::Path;

use super::{AudioError, Result};

mod fallback;
mod media;
mod symphonia;

pub use fallback::{decode_range_16k_auto, decode_to_channels_16k_auto};
pub use media::{has_audio_track, is_video_path, media_channels, media_duration_sec, media_info};
pub use symphonia::{decode_range_16k, decode_to_channels_16k};

/// Верхняя граница каналов: файл с сотней каналов — это атака на память, не музыка.
pub const MAX_CHANNELS: usize = 8;

/// Контракт формата: моно-дорожки 16 кГц `[-1, 1]`. В стерео: [0] = микрофон, [1] = система.
pub fn sanitize_sample(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

/// Целочисленный PCM в `[-1, 1]`: масштаб по битности из заголовка WAV.
pub fn int_sample_to_f32(sample: i32, bits_per_sample: u16) -> f32 {
    let bits = bits_per_sample.clamp(1, 32);
    let scale = 1.0 / (1i64 << (bits - 1)) as f32;
    (sample as f32 * scale).clamp(-1.0, 1.0)
}

pub fn decode_wav_range_16k(
    path: &Path,
    start_sec: f64,
    end_sec: f64,
    channel: Option<usize>,
) -> Result<Vec<f32>> {
    let mut reader =
        hound::WavReader::open(path).map_err(|e| AudioError::Other(format!("wav: {e}")))?;
    let spec = reader.spec();
    if spec.sample_rate != 16_000 {
        return Err(AudioError::Other("WAV не 16 кГц".to_string()));
    }
    let channels = spec.channels as usize;
    if channels == 0 {
        return Err(AudioError::Other("в WAV нет каналов".to_string()));
    }
    let duration = reader.duration();
    let first = ((start_sec.max(0.0) * 16_000.0).floor() as u32).min(duration);
    let last = ((end_sec.max(start_sec) * 16_000.0).ceil() as u32).min(duration);
    if last <= first {
        return Err(AudioError::Other("пустой фрагмент WAV".to_string()));
    }
    let target = channel.filter(|ch| *ch < channels).unwrap_or(0);
    reader
        .seek(first)
        .map_err(|e| AudioError::Other(format!("wav seek: {e}")))?;
    let need = (last - first) as usize * channels;
    let mut out = Vec::with_capacity((last - first) as usize);
    match spec.sample_format {
        hound::SampleFormat::Float => {
            for (index, sample) in reader.samples::<f32>().take(need).enumerate() {
                let sample = sample.map_err(|e| AudioError::Other(format!("wav: {e}")))?;
                if index % channels == target {
                    out.push(sanitize_sample(sample));
                }
            }
        }
        hound::SampleFormat::Int => {
            for (index, sample) in reader.samples::<i32>().take(need).enumerate() {
                let sample = sample.map_err(|e| AudioError::Other(format!("wav: {e}")))?;
                if index % channels == target {
                    out.push(int_sample_to_f32(sample, spec.bits_per_sample));
                }
            }
        }
    }
    if out.is_empty() {
        return Err(AudioError::Other("пустой фрагмент WAV".to_string()));
    }
    Ok(out)
}

pub fn decode_to_mono_16k(path: &Path) -> Result<Vec<f32>> {
    let chans = decode_to_channels_16k(path)?;
    let n = chans.iter().map(|c| c.len()).max().unwrap_or(0);
    let mut mono = vec![0.0f32; n];
    for ch in &chans {
        for (i, &x) in ch.iter().enumerate() {
            mono[i] += x / chans.len() as f32;
        }
    }
    Ok(mono)
}

#[cfg(test)]
#[path = "decode_tests.rs"]
mod tests;
