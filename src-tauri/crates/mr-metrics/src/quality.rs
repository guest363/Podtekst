use std::path::Path;

use hound::WavReader;
use mr_audio::echo::fft::RealFft;

use super::{db_of, merge_spans, percentile, Grade, Quality, Turn, PROSODY_BAND_HZ};

const FRAME: usize = 320;
const HOP: usize = 160;
const FFT_SIZE: usize = 512;
const SAMPLE_RATE: f64 = 16_000.0;
const CHUNK_SEC: f64 = 30.0;
const BANDWIDTH_FRAMES: usize = 40;
const CLIPPING_RATIO: f64 = 0.001;

pub fn analyze(
    path: &Path,
    turns: &[Turn],
    channels: usize,
) -> mr_audio::Result<(Quality, Vec<String>)> {
    let mut reader = WavReader::open(path).map_err(wav_err)?;
    let spec = reader.spec();
    if spec.sample_rate != 16_000 {
        return Err(mr_audio::AudioError::Other("WAV не 16 кГц".to_string()));
    }
    let total_frames = reader.duration() as usize;
    let usable = channels.min(spec.channels as usize).max(1);

    let channels_known = turns.iter().any(|turn| turn.channel.is_some());
    let intervals: Vec<Vec<(f64, f64)>> = (0..usable)
        .map(|channel| {
            let selected = if channels_known { Some(channel) } else { None };
            speech_intervals(turns, selected, usable)
        })
        .collect();
    let mut clipping = vec![0usize; usable];
    let mut sample_count = vec![0usize; usable];
    let mut speech_db: Vec<Vec<f64>> = vec![Vec::new(); usable];
    let mut silence_db: Vec<Vec<f64>> = vec![Vec::new(); usable];
    let mut spectra: Vec<Vec<f64>> = vec![vec![0.0_f64; FFT_SIZE / 2 + 1]; usable];
    let mut spectrum_frames = vec![0usize; usable];

    let chunk_frames = (CHUNK_SEC * SAMPLE_RATE) as usize;
    let mut remaining = total_frames;
    let mut start = 0.0;
    while remaining > 0 {
        let frames = remaining.min(chunk_frames);
        let chunk_start_frame = total_frames - remaining;
        remaining -= frames;
        if reader.seek(chunk_start_frame as u32).is_err() {
            start += frames as f64 / SAMPLE_RATE;
            continue;
        }
        let Ok(by_channel) = read_wav_chunk(&mut reader, spec, frames, usable) else {
            start += frames as f64 / SAMPLE_RATE;
            continue;
        };
        for channel in 0..usable {
            let samples = &by_channel[channel];
            for (index, db) in frame_db(samples).into_iter().enumerate() {
                let center = start + (index * HOP + FRAME / 2) as f64 / SAMPLE_RATE;
                if in_speech(&intervals[channel], center) {
                    speech_db[channel].push(db);
                } else {
                    silence_db[channel].push(db);
                }
            }
            clipping[channel] += samples.iter().filter(|x| x.abs() >= 0.999).count();
            sample_count[channel] += samples.len();
            let limit = BANDWIDTH_FRAMES.saturating_sub(spectrum_frames[channel]);
            spectrum_frames[channel] += collect_spectrum(
                samples,
                start,
                &intervals[channel],
                &mut spectra[channel],
                limit,
            );
        }
        start += frames as f64 / SAMPLE_RATE;
    }

    let mut snr_values = Vec::new();
    for channel in 0..usable {
        if speech_db[channel].len() < 25 || silence_db[channel].len() < 5 {
            continue;
        }
        let Some(speech) = percentile(&speech_db[channel], 0.9) else {
            continue;
        };
        let Some(noise) = percentile(&silence_db[channel], 0.1) else {
            continue;
        };
        // Цифровая тишина не даёт опорного шума; предел измеримого -90 dBFS.
        let noise = noise.max(-90.0);
        snr_values.push((speech - noise).clamp(0.0, 60.0));
    }
    let snr_db = snr_values.into_iter().reduce(f64::min);
    let clipping_ratio = (0..usable)
        .filter(|channel| sample_count[*channel] > 0)
        .map(|channel| clipping[channel] as f64 / sample_count[channel] as f64)
        .reduce(f64::max);
    // Полоса - лучший активный канал: узкий системный звук не должен скрывать
    // просодию микрофона. SNR - худший, чтобы шум не прятался за чистым каналом.
    let bandwidth_hz = (0..usable)
        .filter(|channel| spectra[*channel].iter().any(|power| *power > 0.0))
        .map(|channel| band_edge(&spectra[channel]))
        .reduce(f64::max);
    let channel_balance_db = if usable >= 2 && speech_db[0].len() >= 25 && speech_db[1].len() >= 25
    {
        match (
            percentile(&speech_db[0], 0.5),
            percentile(&speech_db[1], 0.5),
        ) {
            (Some(first), Some(second)) => Some(first - second),
            _ => None,
        }
    } else {
        None
    };

    let mut warnings = Vec::new();
    if snr_db.is_some_and(|v| v < 15.0) {
        warnings.push("low_snr".to_string());
    }
    if clipping_ratio.is_some_and(|v| v > CLIPPING_RATIO) {
        warnings.push("clipping".to_string());
    }
    if bandwidth_hz.is_some_and(|v| v < PROSODY_BAND_HZ) {
        warnings.push("narrow_band".to_string());
    }
    if channel_balance_db.is_some_and(|v| v.abs() > 12.0) {
        warnings.push("channel_balance".to_string());
    }

    let mut quality = Quality {
        grade: Grade::Degraded,
        snr_db,
        clipping_ratio,
        bandwidth_hz,
        channel_balance_db,
    };
    quality.grade = if !quality.permits_prosody() {
        if quality.snr_db.is_some_and(|snr| snr < 10.0) {
            Grade::Unavailable
        } else {
            Grade::Degraded
        }
    } else if quality
        .clipping_ratio
        .is_none_or(|value| value <= CLIPPING_RATIO)
    {
        Grade::Good
    } else {
        Grade::Degraded
    };

    Ok((quality, warnings))
}

fn wav_err(error: hound::Error) -> mr_audio::AudioError {
    mr_audio::AudioError::Other(format!("wav: {error}"))
}

fn sanitize_sample(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

fn read_wav_chunk<R: std::io::Read>(
    reader: &mut WavReader<R>,
    spec: hound::WavSpec,
    frames: usize,
    usable: usize,
) -> mr_audio::Result<Vec<Vec<f32>>> {
    let channels = spec.channels.max(1) as usize;
    let need = frames * channels;
    let mut out: Vec<Vec<f32>> = (0..usable).map(|_| Vec::with_capacity(frames)).collect();
    match spec.sample_format {
        hound::SampleFormat::Float => {
            for (index, sample) in reader.samples::<f32>().take(need).enumerate() {
                let sample = sample.map_err(wav_err)?;
                let channel = index % channels;
                if channel < usable {
                    out[channel].push(sanitize_sample(sample));
                }
            }
        }
        hound::SampleFormat::Int => {
            let bits = spec.bits_per_sample.clamp(1, 32);
            let scale = 1.0 / (1i64 << (bits - 1)) as f32;
            for (index, sample) in reader.samples::<i32>().take(need).enumerate() {
                let sample = sample.map_err(wav_err)?;
                let channel = index % channels;
                if channel < usable {
                    out[channel].push((sample as f32 * scale).clamp(-1.0, 1.0));
                }
            }
        }
    }
    Ok(out)
}

fn frame_db(samples: &[f32]) -> Vec<f64> {
    let mut out = Vec::with_capacity(samples.len() / HOP);
    let mut index = 0;
    while index + FRAME <= samples.len() {
        out.push(db_of(&samples[index..index + FRAME]));
        index += HOP;
    }
    if out.is_empty() && !samples.is_empty() {
        out.push(db_of(samples));
    }
    out
}

fn speech_intervals(turns: &[Turn], channel: Option<usize>, usable: usize) -> Vec<(f64, f64)> {
    let spans = turns
        .iter()
        .filter(|t| t.end > t.start)
        .filter(|t| {
            channel.is_none_or(|expected| {
                t.channel.unwrap_or(0).min(usable.saturating_sub(1)) == expected
            })
        })
        .map(|t| (t.start, t.end))
        .collect();
    merge_spans(spans)
}

fn in_speech(intervals: &[(f64, f64)], time: f64) -> bool {
    let index = intervals.partition_point(|(_, end)| *end < time);
    intervals
        .get(index)
        .is_some_and(|(start, end)| *start <= time && time <= *end)
}

fn hann_window() -> &'static [f32; FFT_SIZE] {
    static WINDOW: std::sync::OnceLock<[f32; FFT_SIZE]> = std::sync::OnceLock::new();
    WINDOW.get_or_init(|| {
        let mut out = [0.0_f32; FFT_SIZE];
        for (i, value) in out.iter_mut().enumerate() {
            *value = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / (FFT_SIZE - 1) as f32).cos();
        }
        out
    })
}

fn collect_spectrum(
    samples: &[f32],
    chunk_start: f64,
    intervals: &[(f64, f64)],
    acc: &mut [f64],
    limit: usize,
) -> usize {
    if limit == 0 {
        return 0;
    }
    let window = hann_window();
    let mut fft = RealFft::new(FFT_SIZE);
    let mut buffer = vec![0.0f32; FFT_SIZE];
    let mut used = 0;
    let mut offset = 0;
    while offset + FFT_SIZE <= samples.len() && used < limit {
        let center = chunk_start + (offset + FFT_SIZE / 2) as f64 / SAMPLE_RATE;
        if in_speech(intervals, center) {
            for (dst, (&sample, &weight)) in buffer
                .iter_mut()
                .zip(samples[offset..offset + FFT_SIZE].iter().zip(window))
            {
                *dst = sample * weight;
            }
            let powers = fft.power_spectrum(&mut buffer);
            for (bin, power) in acc.iter_mut().zip(powers) {
                *bin += *power as f64;
            }
            used += 1;
        }
        offset += HOP;
    }
    used
}

/// Верхняя граница полосы: последний бин не ниже -50 дБ от пика.
/// Доля энергии ниже 95 % не подходит: у чистой речи она уже на ~700 Гц.
fn band_edge(spectrum: &[f64]) -> f64 {
    let peak = spectrum.iter().copied().fold(0.0, f64::max);
    if peak <= 0.0 {
        return 0.0;
    }
    let threshold = peak * 1e-5;
    let last = spectrum
        .iter()
        .rposition(|power| *power >= threshold)
        .unwrap_or(0);
    last as f64 * SAMPLE_RATE / FFT_SIZE as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn band_edge_of_tone_is_low() {
        let mut spectrum = vec![0.0; FFT_SIZE / 2 + 1];
        spectrum[10] = 100.0;
        assert!((300.0..=325.0).contains(&band_edge(&spectrum)));
    }

    #[test]
    fn speech_intervals_use_normalized_channel() {
        let turns = vec![Turn {
            start: 0.0,
            end: 1.0,
            speaker: "A".into(),
            channel: Some(1),
            text: String::new(),
        }];
        assert_eq!(speech_intervals(&turns, Some(0), 1), vec![(0.0, 1.0)]);
        assert!(speech_intervals(&turns, Some(0), 2).is_empty());
        assert_eq!(speech_intervals(&turns, Some(1), 2), vec![(0.0, 1.0)]);
    }

    #[test]
    fn speech_interval_search() {
        let intervals = vec![(1.0, 2.0), (5.0, 6.0)];
        assert!(in_speech(&intervals, 1.5));
        assert!(!in_speech(&intervals, 3.0));
        assert!(in_speech(&intervals, 5.5));
    }

    #[test]
    fn grade_follows_prosody_gate() {
        let clean = Quality {
            snr_db: Some(30.0),
            bandwidth_hz: Some(7_000.0),
            ..Quality::default()
        };
        for (q, want) in [
            (clean.clone(), true),
            (
                Quality {
                    clipping_ratio: Some(0.2),
                    ..clean.clone()
                },
                true,
            ),
            (
                Quality {
                    snr_db: Some(12.0),
                    ..clean.clone()
                },
                false,
            ),
            (
                Quality {
                    bandwidth_hz: Some(3_400.0),
                    ..clean
                },
                false,
            ),
            (Quality::default(), false),
        ] {
            assert_eq!(q.permits_prosody(), want);
        }
    }

    #[test]
    fn frame_db_handles_short_slice() {
        let values = frame_db(&[0.5, -0.5, 0.5, -0.5]);
        assert_eq!(values.len(), 1);
    }
}
