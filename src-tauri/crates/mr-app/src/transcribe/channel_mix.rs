use super::echo::{self, EchoEvidence, FrameClass};

const FRAME_SAMPLES: usize = 8_000;
const MAX_DUP_LAG: i64 = 64;
const DUP_LAG_PROBE_SEC: usize = 30;
const DUP_SAMPLE_CORR: f64 = 0.70;
const SAMPLE_RATE: usize = 16_000;
// Согласовано с echo::MIN_DELAY_SAMPLES (4 мс @ 16 кГц): ниже этого порога эхо не бывает.
const MIN_ECHO_DELAY_SAMPLES: usize = MAX_DUP_LAG as usize;
const MAX_ROOM_LAG: i64 = 32;
const ROOM_CHUNK_SAMPLES: usize = 15 * SAMPLE_RATE;
const ROOM_FULL_SLICE_MAX: usize = 60 * SAMPLE_RATE;
// Калибровка на диктофонных записях и звонках: в помещении |медиана баланса| <= 8 дБ,
// а пик GCC-PHAT у нулевого лага >= 20 и вдвое выше любого дальнего пика.
const ROOM_NEAR_ZERO_PROMINENCE: f32 = 20.0;
const ROOM_MAX_MEDIAN_DB: f32 = 8.0;
const ROOM_ECHO_DOMINANCE: f32 = 2.0;

fn envelope(samples: &[f32]) -> Vec<f32> {
    samples
        .chunks(FRAME_SAMPLES)
        .map(|frame| (frame.iter().map(|x| x * x).sum::<f32>() / frame.len().max(1) as f32).sqrt())
        .collect()
}

fn smooth(values: &[f32]) -> Vec<f32> {
    (0..values.len())
        .map(|i| {
            let lo = i.saturating_sub(1);
            let hi = (i + 2).min(values.len());
            values[lo..hi].iter().sum::<f32>() / (hi - lo) as f32
        })
        .collect()
}

pub(super) fn percentile(values: &[f32], fraction: f32) -> f32 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f32::total_cmp);
    let index = ((sorted.len().saturating_sub(1)) as f32 * fraction).round() as usize;
    sorted.get(index).copied().unwrap_or(0.0)
}

fn correlation(a: &[f32], b: &[f32]) -> f64 {
    let n = a.len().min(b.len());
    if n < 2 {
        return 0.0;
    }
    let mean_a = a[..n].iter().map(|&x| x as f64).sum::<f64>() / n as f64;
    let mean_b = b[..n].iter().map(|&x| x as f64).sum::<f64>() / n as f64;
    let mut cov = 0.0;
    let mut var_a = 0.0;
    let mut var_b = 0.0;
    for (&x, &y) in a[..n].iter().zip(&b[..n]) {
        let dx = x as f64 - mean_a;
        let dy = y as f64 - mean_b;
        cov += dx * dy;
        var_a += dx * dx;
        var_b += dy * dy;
    }
    if var_a < 1e-12 || var_b < 1e-12 {
        return 0.0;
    }
    cov / (var_a.sqrt() * var_b.sqrt())
}

fn sample_correlation_at_lag(a: &[f32], b: &[f32], lag: i64) -> f64 {
    let n = a.len().min(b.len());
    let (a_start, b_start) = if lag >= 0 {
        (lag as usize, 0)
    } else {
        (0, (-lag) as usize)
    };
    if a_start >= n || b_start >= n {
        return 0.0;
    }
    let len = n - a_start.max(b_start);
    if len < 1000 {
        return 0.0;
    }
    let a = &a[a_start..a_start + len];
    let b = &b[b_start..b_start + len];
    let mut sum_a = 0.0;
    let mut sum_b = 0.0;
    let mut count = 0usize;
    for (&x, &y) in a.iter().zip(b).step_by(8) {
        sum_a += x as f64;
        sum_b += y as f64;
        count += 1;
    }
    if count == 0 {
        return 0.0;
    }
    let mean_a = sum_a / count as f64;
    let mean_b = sum_b / count as f64;
    let mut cov = 0.0;
    let mut var_a = 0.0;
    let mut var_b = 0.0;
    for (&x, &y) in a.iter().zip(b).step_by(8) {
        let dx = x as f64 - mean_a;
        let dy = y as f64 - mean_b;
        cov += dx * dy;
        var_a += dx * dx;
        var_b += dy * dy;
    }
    if var_a < 1e-12 || var_b < 1e-12 {
        return 0.0;
    }
    cov / (var_a.sqrt() * var_b.sqrt())
}

fn best_lag_sample_correlation(a: &[f32], b: &[f32]) -> (f64, i64) {
    let probe = a.len().min(b.len()).min(DUP_LAG_PROBE_SEC * 16000);
    let mut best = (sample_correlation_at_lag(&a[..probe], &b[..probe], 0), 0);
    for lag in 1..=MAX_DUP_LAG {
        for candidate in [lag, -lag] {
            let corr = sample_correlation_at_lag(&a[..probe], &b[..probe], candidate);
            if corr > best.0 {
                best = (corr, candidate);
            }
        }
    }
    let full = sample_correlation_at_lag(a, b, best.1);
    (full, best.1)
}

/// Метрики решения «каналы дублируют речь»: без них не видно, какой порог
/// свернул стерео в моно.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct MixStats {
    pub len: usize,
    pub corr: f64,
    pub containment: f64,
    pub jaccard: f64,
    pub sample_corr: f64,
    pub lag: i64,
    pub th0: f32,
    pub th1: f32,
    pub chosen: Option<usize>,
}

#[cfg(test)]
pub(crate) fn mixed_stereo(channels: &[Vec<f32>]) -> Option<usize> {
    mixed_stereo_with_stats(channels).0
}

/// Пороги отсечения независимой активности. Нефинитная корреляция обязана
/// отсекать: сравнение с NaN всегда false, и гейт «проходит» молча.
fn envelope_gate(corr: f64, containment: f64, jaccard: f64) -> bool {
    // shortcut: 0.70/0.85/0.75 — стартовые огибающие пороги отсечения независимой активности.
    corr.is_finite()
        && containment.is_finite()
        && jaccard.is_finite()
        && corr >= 0.70
        && containment >= 0.85
        && jaccard >= 0.75
}

fn low_band(samples: &[f32]) -> Vec<f32> {
    // Полоса 50–350 Гц устойчива к фазовой рассинхронизации ВЧ и joint-stereo кодированию.
    const HP_ALPHA: f32 = 0.9807;
    const LP_ALPHA: f32 = 0.1208;
    let mut hp_prev = 0.0f32;
    let mut hp_y = 0.0f32;
    let mut lp1 = 0.0f32;
    let mut lp2 = 0.0f32;
    samples
        .iter()
        .map(|&x| {
            hp_y = HP_ALPHA * (hp_y + x - hp_prev);
            hp_prev = x;
            lp1 += LP_ALPHA * (hp_y - lp1);
            lp2 += LP_ALPHA * (lp1 - lp2);
            lp2
        })
        .collect()
}

fn low_band_peak_corr(a: &[f32], b: &[f32]) -> Option<f64> {
    let a_lb = low_band(a);
    let b_lb = low_band(b);
    let skip = if a_lb.len().min(b_lb.len()) > 3_200 {
        800
    } else {
        0
    };
    let a_slice = &a_lb[skip..];
    let b_slice = &b_lb[skip..];
    let mut best = 0.0f64;
    for lag in -MAX_ROOM_LAG..=MAX_ROOM_LAG {
        let corr = sample_correlation_at_lag(a_slice, b_slice, lag);
        if !corr.is_finite() {
            return None;
        }
        // Модуль сохраняет НЧ-связь при противофазных капсюлях стереодиктофона.
        best = best.max(corr.abs());
    }
    best.is_finite().then_some(best)
}

fn active_room_chunks(env0: &[f32], env1: &[f32], thresh: f32, len: usize) -> Vec<(usize, usize)> {
    if len <= ROOM_FULL_SLICE_MAX {
        return vec![(0, len)];
    }
    let frames_per_chunk = ROOM_CHUNK_SAMPLES / VAD_FRAME;
    let count_active = |start: usize| {
        let f0 = start / VAD_FRAME;
        let f1 = (f0 + frames_per_chunk).min(env0.len()).min(env1.len());
        (f0..f1).filter(|&i| env0[i].max(env1[i]) > thresh).count()
    };
    let mut candidates = Vec::new();
    let mut start = 0usize;
    while start + ROOM_CHUNK_SAMPLES <= len {
        candidates.push((start, count_active(start)));
        start += ROOM_CHUNK_SAMPLES;
    }
    let tail_start = len.saturating_sub(ROOM_CHUNK_SAMPLES);
    if len % ROOM_CHUNK_SAMPLES >= ROOM_CHUNK_SAMPLES / 4
        && candidates.last().is_none_or(|&(prev, _)| tail_start > prev)
    {
        candidates.push((tail_start, count_active(tail_start)));
    }
    let min_active = frames_per_chunk / 10;
    let mut active_starts: Vec<usize> = candidates
        .iter()
        .filter(|&&(_, count)| count >= min_active)
        .map(|&(s, _)| s)
        .collect();
    if active_starts.is_empty() {
        active_starts = candidates
            .iter()
            .filter(|&&(_, count)| count >= 10)
            .map(|&(s, _)| s)
            .collect();
    }
    if active_starts.is_empty() {
        if let Some(&(best_start, count)) = candidates.iter().max_by_key(|&&(_, count)| count) {
            if count > 0 {
                active_starts.push(best_start);
            }
        }
    }
    let chosen = if active_starts.len() <= 5 {
        active_starts
    } else {
        (0..5)
            .map(|k| active_starts[k * (active_starts.len() - 1) / 4])
            .collect()
    };
    chosen
        .into_iter()
        .map(|s| (s, s + ROOM_CHUNK_SAMPLES))
        .collect()
}

fn is_room_stereo_mix(
    a: &[f32],
    b: &[f32],
    stats: &MixStats,
    echo_prominence: Option<f32>,
) -> bool {
    // Калибровка на стереозаписях: комната держит баланс <= 15 дБ, |медиану| <= 8 дБ и связь у нуля.
    if !stats.corr.is_finite()
        || !stats.containment.is_finite()
        || stats.corr < 0.80
        || stats.containment < 0.85
    {
        return false;
    }
    let env0 = vad_envelope(a);
    let env1 = vad_envelope(b);
    if !env0.iter().chain(&env1).all(|x| x.is_finite()) {
        return false;
    }
    let peak_env: Vec<f32> = env0.iter().zip(&env1).map(|(&l, &r)| l.max(r)).collect();
    let thresh = (percentile(&peak_env, 0.10) * 3.5).max(0.002);
    let diffs_db: Vec<f32> = env0
        .iter()
        .zip(&env1)
        .filter(|&(&l, &r)| l.max(r) > thresh)
        .map(|(&l, &r)| 20.0 * (l.max(1e-9) / r.max(1e-9)).log10())
        .collect();
    if diffs_db.len() < 10 {
        return false;
    }
    let spread_db = percentile(&diffs_db, 0.90) - percentile(&diffs_db, 0.10);
    let median_db = percentile(&diffs_db, 0.50);
    if !spread_db.is_finite()
        || spread_db > 15.0
        || !median_db.is_finite()
        || median_db.abs() > ROOM_MAX_MEDIAN_DB
    {
        return false;
    }
    let chunks = active_room_chunks(&env0, &env1, thresh, a.len().min(b.len()));
    if chunks.is_empty() {
        return false;
    }
    let mut chunk_corrs = Vec::with_capacity(chunks.len());
    for &(start, end) in &chunks {
        let Some(corr) = low_band_peak_corr(&a[start..end], &b[start..end]) else {
            return false;
        };
        chunk_corrs.push(corr);
    }
    chunk_corrs.sort_by(f64::total_cmp);
    let mid = chunk_corrs.len() / 2;
    let lb_corr = if chunk_corrs.len() % 2 == 1 {
        chunk_corrs[mid]
    } else {
        0.5 * (chunk_corrs[mid - 1] + chunk_corrs[mid])
    };
    let lb_matched = lb_corr.is_finite() && lb_corr >= 0.65;
    let mut nz_prom = 0.0f32;
    let phat_matched = if !lb_matched || echo_prominence.is_some() {
        nz_prom = chunks
            .iter()
            .filter_map(|&(start, end)| {
                mr_audio::echo::delay::near_zero_prominence(
                    &a[start..end],
                    &b[start..end],
                    MAX_ROOM_LAG as usize,
                )
                .map(|(_, prom)| prom)
            })
            .fold(0.0f32, f32::max);
        nz_prom >= ROOM_NEAR_ZERO_PROMINENCE
            && echo_prominence.is_none_or(|ep| nz_prom > ep * ROOM_ECHO_DOMINANCE)
    } else {
        false
    };
    let matched = if echo_prominence.is_some() {
        phat_matched
    } else {
        lb_matched || phat_matched
    };
    log::info!(
        target: "audio",
        spread_db = spread_db,
        median_db = median_db,
        lb_corr = lb_corr,
        nz_prom = nz_prom,
        chunks = chunk_corrs.len(),
        matched = matched;
        "ev=audio.mix_room"
    );
    matched
}

pub(crate) fn mixed_stereo_with_stats(channels: &[Vec<f32>]) -> (Option<usize>, MixStats) {
    let mut stats = MixStats::default();
    if channels.len() != 2 {
        return (None, stats);
    }
    let len = channels[0].len().min(channels[1].len());
    stats.len = len;
    if len < FRAME_SAMPLES * 6 {
        return (None, stats);
    }
    let env0 = smooth(&envelope(&channels[0][..len]));
    let env1 = smooth(&envelope(&channels[1][..len]));
    stats.corr = correlation(&env0, &env1);
    stats.th0 = (percentile(&env0, 0.9) * 0.2).max(0.005);
    stats.th1 = (percentile(&env1, 0.9) * 0.2).max(0.005);
    let active0: Vec<bool> = env0.iter().map(|&x| x > stats.th0).collect();
    let active1: Vec<bool> = env1.iter().map(|&x| x > stats.th1).collect();
    let overlap = active0
        .iter()
        .zip(&active1)
        .filter(|(a, b)| **a && **b)
        .count();
    let active_count0 = active0.iter().filter(|&&a| a).count();
    let active_count1 = active1.iter().filter(|&&b| b).count();
    let min_active = active_count0.min(active_count1);
    let max_active = active_count0.max(active_count1);
    if min_active < active0.len() / 20 {
        return (None, stats);
    }
    stats.containment = overlap as f64 / min_active.max(1) as f64;
    let union = active_count0 + active_count1 - overlap;
    stats.jaccard = overlap as f64 / union.max(1) as f64;
    let probe = len.min(BLEED_PROBE_SEC * 16000);
    let echo_prom = if stats.corr.is_finite()
        && stats.containment.is_finite()
        && stats.corr >= 0.70
        && stats.containment >= 0.85
    {
        mr_audio::echo::delay::estimate(&channels[0][..probe], &channels[1][..probe], 8000)
            .and_then(|(delay, prominence)| {
                // shortcut: delay >= 64 (4 мс) и prominence >= 8.0 фиксируют акустическое
                // эхо из динамиков в микрофон; сохраняем для разделения комнаты и спикерфона.
                (prominence.is_finite() && prominence >= 8.0 && delay >= MIN_ECHO_DELAY_SAMPLES)
                    .then_some(prominence)
            })
    } else {
        None
    };

    if min_active * 5 >= max_active * 4
        && envelope_gate(stats.corr, stats.containment, stats.jaccard)
        && echo_prom.is_none()
    {
        // Нулевой лаг не ловит цифровой дубль со сдвигом в несколько сэмплов:
        // ищем максимум в пределах 4 мс, дальше это уже акустическое эхо.
        let (sample_corr, lag) =
            best_lag_sample_correlation(&channels[0][..len], &channels[1][..len]);
        stats.sample_corr = sample_corr;
        stats.lag = lag;
        if !sample_corr.is_finite() {
            return (None, stats);
        }
        if sample_corr >= DUP_SAMPLE_CORR {
            stats.chosen = Some(if stats.th1 > stats.th0 { 1 } else { 0 });
            return (stats.chosen, stats);
        }
    }

    if is_room_stereo_mix(&channels[0][..len], &channels[1][..len], &stats, echo_prom) {
        stats.chosen = Some(if stats.th1 > stats.th0 { 1 } else { 0 });
        return (stats.chosen, stats);
    }
    (None, stats)
}

const VAD_FRAME: usize = 512;
const BLEED_PROBE_SEC: usize = 60;
pub(super) fn vad_envelope(samples: &[f32]) -> Vec<f32> {
    samples
        .chunks(VAD_FRAME)
        .map(|frame| (frame.iter().map(|x| x * x).sum::<f32>() / frame.len().max(1) as f32).sqrt())
        .collect()
}

pub(super) fn window_corr(a: &[f32], b: &[f32], center: usize, other: usize, half: usize) -> f64 {
    let left = center.min(other).min(half);
    let right = (a.len().saturating_sub(center + 1))
        .min(b.len().saturating_sub(other + 1))
        .min(half);
    let n = left + right + 1;
    if n < 4 {
        return 0.0;
    }
    let aa = &a[center - left..=center + right];
    let bb = &b[other - left..=other + right];
    let mean_a = aa.iter().map(|&x| x as f64).sum::<f64>() / n as f64;
    let mean_b = bb.iter().map(|&x| x as f64).sum::<f64>() / n as f64;
    let mut cov = 0.0;
    let mut var_a = 0.0;
    let mut var_b = 0.0;
    for (&x, &y) in aa.iter().zip(bb) {
        let dx = x as f64 - mean_a;
        let dy = y as f64 - mean_b;
        cov += dx * dy;
        var_a += dx * dx;
        var_b += dy * dy;
    }
    if var_a < 1e-12 || var_b < 1e-12 {
        return 0.0;
    }
    cov / (var_a.sqrt() * var_b.sqrt())
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct BleedStats {
    pub delay: usize,
    pub prominence: f32,
    pub suppressed: usize,
    pub frames: usize,
    pub probe_sec: f64,
}

/// Ниже этого уровня VAD-вероятность не опускается: если гейт ошибся,
/// ASR всё равно получает слабую локальную речь.
pub(crate) const SUPPRESSION_FLOOR: f32 = 0.05;

pub(crate) fn classify_echo(
    mic: &[f32],
    system: &[f32],
    mic_probs: Option<&[f32]>,
) -> Option<EchoEvidence> {
    echo::detect(mic, system, mic_probs)
}

pub(crate) fn apply_vad_gate(vad_probs: &mut [f32], evidence: &EchoEvidence) -> usize {
    let frames = vad_probs.len().min(evidence.frames.len());
    let mut suppressed = 0usize;
    for (frame, prob) in vad_probs.iter_mut().enumerate().take(frames) {
        if evidence.frames[frame] != FrameClass::EchoOnly {
            continue;
        }
        if *prob > SUPPRESSION_FLOOR {
            *prob = SUPPRESSION_FLOOR;
            suppressed += 1;
        }
    }
    suppressed
}

fn best_bleed_probe(mic: &[f32], system: &[f32]) -> Option<(usize, f32)> {
    let len = mic.len().min(system.len());
    let window = (BLEED_PROBE_SEC * 16000).min(len);
    if window < 16000 * 2 {
        return None;
    }
    let mut best: Option<(usize, f32)> = None;
    for fraction in [0.0, 0.25, 0.5, 0.75, 0.9] {
        let start = ((len - window) as f64 * fraction) as usize;
        let end = start + window;
        if let Some((delay, prominence)) =
            mr_audio::echo::delay::estimate(&mic[start..end], &system[start..end], 8000)
        {
            if prominence.is_finite()
                && best.is_none_or(|(_, best_prominence)| prominence > best_prominence)
            {
                best = Some((delay, prominence));
            }
        }
    }
    best
}

/// Слабое эхо (< `echo::STRONG_PROMINENCE`) обрабатывается старым покадровым
/// гейтом: он не меняет границы VAD-сегментов и не трогает эмбеддинги.
pub(crate) fn suppress_mic_bleed_with_stats(
    mic: &[f32],
    system: &[f32],
    vad_probs: &mut [f32],
) -> BleedStats {
    let mut stats = BleedStats::default();
    let len = mic.len().min(system.len());
    let probe = len.min(BLEED_PROBE_SEC * 16000);
    stats.probe_sec = probe as f64 / 16000.0;
    if probe < 16000 * 2 {
        return stats;
    }
    let Some((delay, prominence)) = best_bleed_probe(mic, system) else {
        return stats;
    };
    stats.delay = delay;
    stats.prominence = prominence;
    if !prominence.is_finite() || prominence < 8.0 || delay < MIN_ECHO_DELAY_SAMPLES {
        return stats;
    }
    let mic_env = vad_envelope(mic);
    let sys_env = vad_envelope(system);
    let frames = mic_env.len().min(sys_env.len()).min(vad_probs.len());
    stats.frames = frames;
    let delay_frames = delay / VAD_FRAME;
    let mut suppressed = 0;
    for frame in 0..frames {
        if vad_probs[frame] < 0.1 {
            continue;
        }
        let Some(other) = frame.checked_sub(delay_frames) else {
            continue;
        };
        if other >= sys_env.len() {
            continue;
        }
        let mic_level = mic_env[frame];
        let sys_level = sys_env[other];
        if sys_level < 0.005 || mic_level < 0.001 {
            continue;
        }
        let corr = window_corr(&mic_env, &sys_env, frame, other, 10);
        let corr_prev = if other > 0 {
            window_corr(&mic_env, &sys_env, frame, other - 1, 10)
        } else {
            0.0
        };
        let corr_next = if other + 1 < sys_env.len() {
            window_corr(&mic_env, &sys_env, frame, other + 1, 10)
        } else {
            0.0
        };
        let high_corr = corr.max(corr_prev).max(corr_next);
        let max_ratio = if high_corr > 0.75 { 3.0 } else { 1.2 };
        if mic_level > sys_level * max_ratio || high_corr <= 0.65 {
            continue;
        }
        vad_probs[frame] = vad_probs[frame].min(SUPPRESSION_FLOOR);
        suppressed += 1;
    }
    stats.suppressed = suppressed;
    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcg(seed: &mut u64) -> f32 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((*seed >> 33) as f32 / u32::MAX as f32) - 0.5
    }

    fn bursts(len: usize, spans: &[(f64, f64)], gain: f32, seed: u64) -> Vec<f32> {
        let mut noise = seed;
        (0..len)
            .map(|i| {
                let t = i as f64 / 16000.0;
                let speech = spans.iter().any(|&(a, b)| t >= a && t < b);
                let tone = (2.0 * std::f64::consts::PI * 220.0 * t).sin() as f32;
                if speech {
                    tone * gain
                } else {
                    lcg(&mut noise) * 0.002
                }
            })
            .collect()
    }

    fn chirp_bursts(len: usize, spans: &[(f64, f64)], gain: f32) -> Vec<f32> {
        let mut phase = 0.0f64;
        (0..len)
            .map(|i| {
                let t = i as f64 / 16000.0;
                if spans.iter().any(|&(a, b)| t >= a && t < b) {
                    let freq = 300.0 + 2000.0 * t / 4.0;
                    phase += std::f64::consts::TAU * freq / 16000.0;
                    (phase.sin() as f32) * gain
                } else {
                    0.0
                }
            })
            .collect()
    }

    fn delayed_signal(signal: &[f32], delay: usize, gain: f32) -> Vec<f32> {
        let mut out = vec![0.0f32; delay];
        out.extend(signal[..signal.len() - delay].iter().map(|x| x * gain));
        out
    }

    #[test]
    fn nan_correlation_fails_duplicate_gate() {
        assert!(!envelope_gate(f64::NAN, 1.0, 1.0));
        assert!(!envelope_gate(0.9, f64::NAN, 1.0));
        assert!(!envelope_gate(0.9, 0.9, f64::NAN));
        assert!(envelope_gate(0.9, 0.9, 0.9));
    }

    #[test]
    fn non_finite_samples_never_collapse_stereo_to_one_channel() {
        let len = 16_000 * 4;
        let spans = [(0.0, 4.0)];
        let mut channel = chirp_bursts(len, &spans, 0.3);
        channel[5_000] = f32::NAN;
        let other = chirp_bursts(len, &spans, 0.3);
        let (chosen, stats) = mixed_stereo_with_stats(&[channel, other]);
        assert_eq!(chosen, None, "{stats:?}");
    }

    #[test]
    fn bleed_from_system_is_gated_in_mic_vad() {
        let len = 16_000 * 4;
        let system = chirp_bursts(len, &[(0.5, 2.0), (2.5, 4.0)], 0.2);
        let delay = 1000usize;
        let mic = delayed_signal(&system, delay, 0.1);
        let mut probs = vec![1.0f32; len.div_ceil(VAD_FRAME)];
        let stats = suppress_mic_bleed_with_stats(&mic, &system, &mut probs);
        assert!(stats.suppressed > 0, "пролезание не найдено");
        assert!(probs[20] <= 0.20, "дальний спикер остался в микрофоне");
        assert_eq!(stats.delay, delay);
        assert!(stats.prominence >= 8.0);
        assert!(stats.probe_sec > 3.0);
    }

    #[test]
    fn double_talk_keeps_mic_speech() {
        let len = 16_000 * 4;
        let system = chirp_bursts(len, &[(0.5, 4.0)], 0.2);
        let mut mic = delayed_signal(&system, 1000, 0.1);
        let user = bursts(len, &[(1.0, 2.0)], 0.3, 13);
        for (m, u) in mic.iter_mut().zip(user) {
            *m += u;
        }
        let mut probs = vec![1.0f32; len.div_ceil(VAD_FRAME)];
        suppress_mic_bleed_with_stats(&mic, &system, &mut probs);
        let frame = 16_000 / VAD_FRAME + 2;
        assert!(probs[frame] > 0.0, "реплика пользователя подавлена");
    }

    #[test]
    fn window_corr_boundary_alignment_keeps_exact_lag() {
        let env_a = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
        let env_b = vec![0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
        let corr = window_corr(&env_a, &env_b, 3, 5, 5);
        assert!((corr - 1.0).abs() < 1e-6, "corr: {corr}");
    }

    #[test]
    fn delayed_gained_duplicate_is_detected() {
        let len = 16_000 * 8;
        let a = bursts(len, &[(0.0, 2.0), (2.5, 4.0), (5.0, 7.5)], 0.2, 21);
        let delay = 6usize;
        let b = delayed_signal(&a, delay, 1.8);
        let (chosen, stats) = mixed_stereo_with_stats(&[a, b]);
        assert_eq!(chosen, Some(1));
        assert_eq!(stats.lag.abs(), delay as i64);
        assert!(stats.sample_corr >= DUP_SAMPLE_CORR, "{stats:?}");
    }

    #[test]
    fn mix_stats_explain_decision() {
        let len = 16_000 * 8;
        let spans = [(0.0, 2.0), (2.5, 4.0), (5.0, 7.5)];
        let a = bursts(len, &spans, 0.2, 11);
        let b: Vec<f32> = bursts(len, &spans, 0.35, 12)
            .iter()
            .map(|x| x * 0.8)
            .collect();
        let (chosen, stats) = mixed_stereo_with_stats(&[a, b]);
        assert_eq!(chosen, Some(1));
        assert!(stats.corr >= 0.7 && stats.containment >= 0.85 && stats.jaccard >= 0.75);
        assert_eq!(stats.chosen, Some(1));
        assert!(stats.sample_corr >= DUP_SAMPLE_CORR, "{stats:?}");

        let (chosen, stats) = mixed_stereo_with_stats(&[vec![0.0; 100], vec![0.0; 100]]);
        assert!(chosen.is_none());
        assert_eq!(stats.len, 100);
    }

    #[test]
    fn bleed_is_found_after_silent_first_minute() {
        let len = 16_000 * 130;
        let system = chirp_bursts(len, &[(66.0, 69.0), (72.0, 76.0), (100.0, 103.0)], 0.2);
        let mic = delayed_signal(&system, 1000, 0.1);
        let mut probs = vec![1.0f32; len.div_ceil(VAD_FRAME)];
        let stats = suppress_mic_bleed_with_stats(&mic, &system, &mut probs);
        assert!(stats.suppressed > 0, "позднее эхо не найдено");
        let late = 60 * 16_000 / VAD_FRAME;
        assert!(probs[late..].iter().any(|&p| p <= 0.20));
    }

    #[test]
    fn vad_gate_touches_only_echo_frames() {
        let evidence = crate::transcribe::test_support::echo_frames(
            vec![
                FrameClass::EchoOnly,
                FrameClass::DoubleTalk,
                FrameClass::LocalOnly,
                FrameClass::Uncertain,
            ],
            12.0,
        );
        let mut probs = vec![1.0f32; 4];
        assert_eq!(apply_vad_gate(&mut probs, &evidence), 1);
        assert_eq!(probs, vec![SUPPRESSION_FLOOR, 1.0, 1.0, 1.0]);
    }

    #[test]
    fn independent_and_delayed_channels_are_not_mixed() {
        let len = 16_000 * 8;
        let a = bursts(len, &[(0.0, 2.0), (5.0, 6.0)], 0.2, 3);
        let b = bursts(len, &[(2.5, 4.0), (6.5, 8.0)], 0.2, 4);
        assert!(mixed_stereo(&[a, b]).is_none());

        let base = bursts(len, &[(0.0, 2.0), (4.0, 6.0)], 0.2, 7);
        let mut extra = bursts(len, &[(0.0, 1.0), (2.5, 5.5)], 0.3, 8);
        for (i, &x) in base.iter().enumerate() {
            extra[i] += x * 0.3;
        }
        assert!(mixed_stereo(&[base, extra]).is_none());

        let mono = bursts(len, &[(0.0, 2.0)], 0.2, 5);
        assert!(mixed_stereo(std::slice::from_ref(&mono)).is_none());
        assert!(mixed_stereo(&[mono.clone(), mono.clone(), mono]).is_none());

        let system = chirp_bursts(len, &[(0.5, 2.5), (3.0, 5.0), (5.5, 7.5)], 0.3);
        let mic = delayed_signal(&system, 900, 0.4);
        assert!(mixed_stereo(&[mic, system]).is_none());
    }

    fn room_stereo_pair(len: usize, spans: &[(f64, f64)], lag: usize) -> [Vec<f32>; 2] {
        let mut noise = 99u64;
        let mut ch0 = vec![0.0f32; len];
        let mut ch1 = vec![0.0f32; len];
        for i in 0..len {
            let t = i as f64 / 16_000.0;
            if spans.iter().any(|&(a, b)| t >= a && t < b) {
                let t_lag = i.saturating_sub(lag) as f64 / 16_000.0;
                let lb0 = 0.14 * (std::f64::consts::TAU * 150.0 * t).sin()
                    + 0.10 * (std::f64::consts::TAU * 240.0 * t).sin();
                let lb1 = 0.14 * (std::f64::consts::TAU * 150.0 * t_lag).sin()
                    + 0.10 * (std::f64::consts::TAU * 240.0 * t_lag).sin();
                let hf0 = 0.26 * (std::f64::consts::TAU * 1150.0 * t).sin();
                let hf1 = 0.26 * (std::f64::consts::TAU * 1850.0 * t).sin();
                ch0[i] = (lb0 + hf0) as f32;
                ch1[i] = 1.35 * (lb1 + hf1) as f32;
            } else {
                ch0[i] = lcg(&mut noise) * 0.001;
                ch1[i] = lcg(&mut noise) * 0.001;
            }
        }
        [ch0, ch1]
    }

    #[test]
    fn room_stereo_with_decorrelated_hf_and_coherent_low_band_collapses() {
        let short_pair = room_stereo_pair(16_000 * 8, &[(0.5, 2.5), (3.0, 5.0), (5.5, 7.5)], 2);
        let (chosen, stats) = mixed_stereo_with_stats(&short_pair);
        assert!(stats.sample_corr < DUP_SAMPLE_CORR, "{stats:?}");
        assert_eq!(chosen, Some(1), "{stats:?}");

        let long_pair =
            room_stereo_pair(16_000 * 90, &[(20.0, 40.0), (45.0, 65.0), (70.0, 88.0)], 3);
        let (chosen_long, stats_long) = mixed_stereo_with_stats(&long_pair);
        assert!(stats_long.sample_corr < DUP_SAMPLE_CORR, "{stats_long:?}");
        assert_eq!(chosen_long, Some(1), "{stats_long:?}");
    }

    #[test]
    fn asymmetric_zero_lag_bleed_with_extra_speech_is_not_mixed() {
        let len = 16_000 * 20;
        let mut noise = 42u64;
        let mut ch0 = vec![0.0f32; len];
        let mut ch1 = vec![0.0f32; len];
        for i in 0..len {
            let t = i as f64 / 16_000.0;
            let both_active = (0.5..5.5).contains(&t) || (10.0..13.8).contains(&t);
            let local_only = (13.8..15.0).contains(&t);
            let lb = 0.18 * (std::f64::consts::TAU * 180.0 * t).sin()
                + 0.18 * (std::f64::consts::TAU * 250.0 * t).sin();
            if both_active {
                let hf0 = 0.22 * (std::f64::consts::TAU * 1150.0 * t).sin();
                let hf1 = 0.28 * (std::f64::consts::TAU * 1850.0 * t).sin();
                ch0[i] = (0.6 * lb + hf0) as f32;
                ch1[i] = (lb + hf1) as f32;
            } else if local_only {
                let hf0 = 0.22 * (std::f64::consts::TAU * 1150.0 * t).sin();
                ch0[i] = (lb + hf0) as f32;
                ch1[i] = (0.04 * lb) as f32;
            } else {
                ch0[i] = lcg(&mut noise) * 0.001;
                ch1[i] = lcg(&mut noise) * 0.001;
            }
        }
        let (chosen, stats) = mixed_stereo_with_stats(&[ch0, ch1]);
        assert!(stats.sample_corr < DUP_SAMPLE_CORR, "{stats:?}");
        assert!(
            stats.corr >= 0.80 && stats.containment >= 0.85 && stats.jaccard >= 0.80,
            "{stats:?}"
        );
        assert_eq!(chosen, None, "{stats:?}");
    }

    #[test]
    fn near_zero_lag_bleed_is_not_suppressed() {
        let len = 16_000 * 4;
        let spans = [(0.5, 2.0), (2.5, 4.0)];
        let system = chirp_bursts(len, &spans, 0.2);
        let delay = 2usize;
        let mut mic = vec![0.0f32; delay];
        mic.extend(system[..system.len() - delay].iter().map(|x| x * 0.5));
        let mut probs = vec![1.0f32; len.div_ceil(VAD_FRAME)];
        let stats = suppress_mic_bleed_with_stats(&mic, &system, &mut probs);
        assert_eq!(stats.delay, delay);
        assert!(stats.prominence >= 8.0, "{stats:?}");
        assert_eq!(stats.suppressed, 0);
        assert!(probs.iter().all(|&p| (p - 1.0).abs() < f32::EPSILON));
    }

    #[test]
    fn inverted_asymmetric_room_stereo_collapses() {
        let len = 16_000 * 10;
        let mut ch0 = vec![0.0f32; len];
        let mut ch1 = vec![0.0f32; len];
        let mut phase = 0.0f64;
        for i in 0..len {
            let t = i as f64 / 16_000.0;
            let near = (2.0..4.0).contains(&t);
            let far = (4.5..9.5).contains(&t);
            if near || far {
                let freq = 350.0 + 2800.0 * ((t * 1.7) % 1.0);
                phase += std::f64::consts::TAU * freq / 16_000.0;
                let s = phase.sin() as f32;
                ch0[i] = s * if near { 0.30 } else { 0.04 };
                if i >= 3 {
                    ch1[i - 3] = -s * if near { 0.25 } else { 0.035 };
                }
            }
        }
        let (chosen, stats) = mixed_stereo_with_stats(&[ch0, ch1]);
        assert!(chosen.is_some(), "{stats:?}");
    }

    #[test]
    fn split_stereo_with_acoustic_echo_stays_separate() {
        let len = 16_000 * 8;
        let system = chirp_bursts(len, &[(0.5, 2.5), (3.0, 5.0), (5.5, 7.5)], 0.3);
        let mut mic = delayed_signal(&system, 600, 0.45);
        for (i, sample) in mic.iter_mut().enumerate() {
            if (1.0..1.8).contains(&(i as f64 / 16_000.0)) {
                *sample += 0.25 * (std::f32::consts::TAU * 600.0 * i as f32 / 16_000.0).sin();
            }
        }
        let (chosen, stats) = mixed_stereo_with_stats(&[mic, system]);
        assert_eq!(chosen, None, "{stats:?}");
    }
}
