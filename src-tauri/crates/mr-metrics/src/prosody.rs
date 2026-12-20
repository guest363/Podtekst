use std::collections::HashMap;
use std::path::Path;

use mr_audio::decode::decode_wav_range_16k;

use super::{db_of, median_sorted, percentile_sorted, vowels, Turn};

const RATE: f32 = 8_000.0;
const FRAME: usize = 256;
const HOP: usize = 128;
const F0_MIN: f32 = 60.0;
const F0_MAX: f32 = 500.0;
const MAX_TAU: usize = 135;
const MIN_VOICED_SEC: f64 = 1.5;
const MIN_TURN_SEC: f64 = 0.3;
const MAX_TURN_SEC: f64 = 300.0;
const CLARITY_MIN: f32 = 0.3;

#[derive(Debug, Clone, Default)]
pub struct SpeakerProsody {
    pub f0_median_hz: Option<f64>,
    pub f0_iqr_st: Option<f64>,
    pub f0_range_st: Option<f64>,
    pub energy_dbfs: Option<f64>,
    pub energy_iqr_db: Option<f64>,
    pub voiced_sec: f64,
    pub pause_share: Option<f64>,
    pub vowels: f64,
}

#[derive(Default)]
struct Acc {
    f0_hz: Vec<f32>,
    energy_db: Vec<f64>,
    voiced_sec: f64,
    pause_sec: f64,
    total_sec: f64,
    vowels: f64,
}

pub fn analyze(
    path: &Path,
    turns: &[Turn],
    channels: usize,
) -> mr_audio::Result<HashMap<String, SpeakerProsody>> {
    let mut acc: HashMap<&str, Acc> = HashMap::new();
    let mut eligible = 0usize;
    let mut decoded = 0usize;
    for turn in turns {
        let duration = turn.end - turn.start;
        if duration < MIN_TURN_SEC {
            continue;
        }
        eligible += 1;
        let end = (turn.start + duration.min(MAX_TURN_SEC)).min(turn.end);
        let channel = turn.channel.unwrap_or(0).min(channels.saturating_sub(1));
        let Ok(samples) = decode_wav_range_16k(path, turn.start, end, Some(channel)) else {
            continue;
        };
        decoded += 1;
        let entry = acc.entry(turn.speaker.as_str()).or_default();
        entry.vowels += vowels(&turn.text) as f64 * ((end - turn.start) / duration).clamp(0.0, 1.0);
        analyze_turn(&samples, entry);
    }
    if eligible > 0 && decoded == 0 {
        return Err(mr_audio::AudioError::Other(
            "не удалось декодировать речь для просодии".to_string(),
        ));
    }

    let mut out = HashMap::new();
    for (speaker, acc) in acc {
        if acc.voiced_sec < MIN_VOICED_SEC {
            continue;
        }
        let mut f0_hz: Vec<f64> = acc.f0_hz.iter().map(|v| *v as f64).collect();
        f0_hz.sort_by(f64::total_cmp);
        let semitones: Vec<f64> = f0_hz.iter().map(|hz| 12.0 * (*hz / 27.5).log2()).collect();
        let f0_median_hz = median_sorted(&f0_hz);
        let f0_iqr_st = match (
            percentile_sorted(&semitones, 0.25),
            percentile_sorted(&semitones, 0.75),
        ) {
            (Some(low), Some(high)) => Some(high - low),
            _ => None,
        };
        let f0_range_st = match (
            percentile_sorted(&semitones, 0.05),
            percentile_sorted(&semitones, 0.95),
        ) {
            (Some(low), Some(high)) => Some(high - low),
            _ => None,
        };
        let mut energy = acc.energy_db;
        energy.sort_by(f64::total_cmp);
        out.insert(
            speaker.to_string(),
            SpeakerProsody {
                f0_median_hz,
                f0_iqr_st,
                f0_range_st,
                energy_dbfs: median_sorted(&energy),
                energy_iqr_db: match (
                    percentile_sorted(&energy, 0.25),
                    percentile_sorted(&energy, 0.75),
                ) {
                    (Some(low), Some(high)) => Some(high - low),
                    _ => None,
                },
                voiced_sec: acc.voiced_sec,
                pause_share: (acc.total_sec > 0.0).then(|| acc.pause_sec / acc.total_sec),
                vowels: acc.vowels,
            },
        );
    }
    Ok(out)
}

fn analyze_turn(samples: &[f32], acc: &mut Acc) {
    let decimated: Vec<f32> = samples
        .chunks(2)
        .map(|pair| 0.5 * (pair[0] + pair.get(1).copied().unwrap_or(0.0)))
        .collect();
    if decimated.len() < FRAME {
        return;
    }

    let mut db: Vec<f64> = Vec::with_capacity(decimated.len() / HOP);
    let mut offset = 0;
    while offset + FRAME <= decimated.len() {
        db.push(db_of(&decimated[offset..offset + FRAME]));
        offset += HOP;
    }
    db.sort_by(f64::total_cmp);
    let Some(noise) = percentile_sorted(&db, 0.1) else {
        return;
    };
    let threshold = (noise + 10.0).clamp(-55.0, -30.0);
    // F0 считается только по чистым кадрам: тихие дают октавные ошибки и смещают медиану.
    let f0_threshold = threshold.max(-45.0);

    let frame_sec = HOP as f64 / RATE as f64;
    for (index, value) in db.iter().enumerate() {
        let offset = index * HOP;
        let frame = &decimated[offset..offset + FRAME];
        acc.total_sec += frame_sec;
        if *value <= threshold {
            acc.pause_sec += frame_sec;
            continue;
        }
        acc.voiced_sec += frame_sec;
        acc.energy_db.push(*value);
        if *value > f0_threshold {
            if let Some((hz, clarity)) = yin(frame) {
                if clarity >= CLARITY_MIN {
                    acc.f0_hz.push(hz);
                }
            }
        }
    }
}

fn yin(frame: &[f32]) -> Option<(f32, f32)> {
    let tau_min = (RATE / F0_MAX).floor() as usize;
    let tau_max = (RATE / F0_MIN).ceil() as usize;
    if tau_max > MAX_TAU || frame.len() <= tau_max + 1 {
        return None;
    }
    let window = frame.len() - tau_max;
    let mut normalized = [1.0_f32; MAX_TAU + 1];
    let mut running = 0.0;
    for tau in 1..=tau_max {
        let mut sum = 0.0;
        for index in 0..window {
            let delta = frame[index] - frame[index + tau];
            sum += delta * delta;
        }
        running += sum;
        if running > 1e-12 {
            normalized[tau] = sum * tau as f32 / running;
        }
    }
    let best = (tau_min..tau_max)
        .find(|tau| normalized[*tau] < 0.1 && normalized[*tau] <= normalized[tau + 1])
        .or_else(|| (tau_min..=tau_max).min_by(|a, b| normalized[*a].total_cmp(&normalized[*b])))?;
    let tau = refined_tau(&normalized[..=tau_max], best).clamp(tau_min as f32, tau_max as f32);
    let hz = RATE / tau;
    if !hz.is_finite() || hz <= 0.0 {
        return None;
    }
    Some((hz, 1.0 - normalized[best]))
}

/// Минимум CMNDF между отсчётами: без параболы F0 квантуется шагом сетки (5 Гц на 200 Гц).
/// Интерполируем только настоящий локальный минимум и ограничиваем сдвиг полушагом.
fn refined_tau(normalized: &[f32], tau: usize) -> f32 {
    if tau == 0 || tau + 1 >= normalized.len() {
        return tau as f32;
    }
    let (low, mid, high) = (normalized[tau - 1], normalized[tau], normalized[tau + 1]);
    if mid > low || mid > high {
        return tau as f32;
    }
    let curvature = low - 2.0 * mid + high;
    if curvature <= 1e-12 {
        return tau as f32;
    }
    let delta = ((low - high) / (2.0 * curvature)).clamp(-0.5, 0.5);
    let refined = tau as f32 + delta;
    if refined.is_finite() && refined > 0.0 {
        refined
    } else {
        tau as f32
    }
}

/// Медиана частоты основного тона (F0, Гц) по фрагменту 16 кГц.
/// Короткие или глухие участки дают `None`, чтобы не искажать сверку спикеров.
pub fn estimate_f0_median_hz(samples_16k: &[f32]) -> Option<f64> {
    let mut acc = Acc::default();
    analyze_turn(samples_16k, &mut acc);
    if acc.voiced_sec < 0.4 || acc.f0_hz.len() < 10 {
        return None;
    }
    let vals: Vec<f64> = acc.f0_hz.iter().copied().map(f64::from).collect();
    super::median(&vals)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f32, rate: f32, secs: f32) -> Vec<f32> {
        (0..(rate * secs) as usize)
            .map(|i| (std::f32::consts::TAU * freq * i as f32 / rate).sin() * 0.5)
            .collect()
    }

    #[test]
    fn yin_finds_tone() {
        let samples = tone(220.0, RATE, 0.1);
        let (hz, clarity) = yin(&samples[..FRAME]).expect("pitch");
        assert!((hz - 220.0).abs() < 1.0, "hz={hz}");
        assert!(clarity > 0.8, "clarity={clarity}");
    }

    #[test]
    fn yin_clamps_to_f0_range_and_ignores_non_minimum() {
        let samples = tone(520.0, RATE, 0.1);
        let (hz, _) = yin(&samples[..FRAME]).expect("pitch");
        assert!((F0_MIN..=F0_MAX).contains(&hz), "hz={hz}");
        let normalized = [0.4_f32, 0.4, 0.2, 0.3];
        assert_eq!(refined_tau(&normalized, 1), 1.0);
        let tau_max = (RATE / F0_MIN).ceil() as usize;
        assert!(tau_max <= MAX_TAU);
    }

    #[test]
    fn pause_detected_in_silence() {
        let mut acc = Acc::default();
        analyze_turn(&vec![0.0; 16_000], &mut acc);
        assert_eq!(acc.voiced_sec, 0.0);
        assert!(acc.pause_sec > 0.5);
    }

    #[test]
    fn estimate_f0_median_hz_distinguishes_registers() {
        let synth = |hz: f32| -> Vec<f32> {
            (0..24_000)
                .map(|i| {
                    let t = i as f32 / 16_000.0;
                    0.2 * (std::f32::consts::TAU * hz * t).sin()
                        + 0.1 * (std::f32::consts::TAU * 2.0 * hz * t).sin()
                })
                .collect()
        };
        let low = estimate_f0_median_hz(&synth(125.0)).expect("f0 для низкого тона");
        let high = estimate_f0_median_hz(&synth(210.0)).expect("f0 для высокого тона");
        assert!((118.0..=132.0).contains(&low), "low f0={low}");
        assert!((200.0..=220.0).contains(&high), "high f0={high}");
        assert_eq!(estimate_f0_median_hz(&vec![0.0; 16_000]), None);
    }
}
