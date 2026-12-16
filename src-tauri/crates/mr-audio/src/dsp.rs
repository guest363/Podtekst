struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Biquad {
    fn from_coeffs(b0: f32, b1: f32, b2: f32, a0: f32, a1: f32, a2: f32) -> Self {
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    fn high_pass(cutoff_hz: f32, sample_rate_hz: f32) -> Self {
        let w0 = 2.0 * std::f32::consts::PI * cutoff_hz / sample_rate_hz;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * std::f32::consts::FRAC_1_SQRT_2);
        Self::from_coeffs(
            (1.0 + cos_w0) * 0.5,
            -(1.0 + cos_w0),
            (1.0 + cos_w0) * 0.5,
            1.0 + alpha,
            -2.0 * cos_w0,
            1.0 - alpha,
        )
    }

    fn peaking_eq(freq_hz: f32, q: f32, gain_db: f32, sample_rate_hz: f32) -> Self {
        let a = 10.0_f32.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f32::consts::PI * freq_hz / sample_rate_hz;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        Self::from_coeffs(
            1.0 + alpha * a,
            -2.0 * cos_w0,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * cos_w0,
            1.0 - alpha / a,
        )
    }

    fn high_shelf(freq_hz: f32, q: f32, gain_db: f32, sample_rate_hz: f32) -> Self {
        let a = 10.0_f32.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f32::consts::PI * freq_hz / sample_rate_hz;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
        Self::from_coeffs(
            a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
            a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
            (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
            2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
            (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
        )
    }

    fn push(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

#[derive(Debug, Clone, Copy)]
pub struct AgcStats {
    pub noise_floor: f32,
    pub speech_rms: f32,
    pub gain_p50: f32,
    pub gain_p95: f32,
    pub amplified_fraction: f32,
}

const WINDOW: usize = 1600;
const BLOCK_FRAMES: usize = 200;
const BRIDGE_MAX_GAP: usize = 5;
const ACTIVE_FLOOR_MULT: f32 = 1.8;
const SPEECH_GATE_MULT: f32 = 2.5;
pub const TARGET_RMS: f32 = 0.1;
pub const MAX_GAIN: f32 = 100.0;

fn percentile(sorted: &[f32], fraction: f32) -> f32 {
    sorted
        .get(((sorted.len().saturating_sub(1)) as f32 * fraction).round() as usize)
        .copied()
        .unwrap_or(0.0)
}

pub struct AgcPlan {
    noise_floor: f32,
    speech_rms: f32,
    desired: Vec<f32>,
    active: Vec<bool>,
}

fn bridge_internal_gaps(active: &mut [bool], max_gap: usize) {
    let mut last_on: Option<usize> = None;
    for idx in 0..active.len() {
        if !active[idx] {
            continue;
        }
        if let Some(prev) = last_on {
            let gap = idx - prev - 1;
            if (1..=max_gap).contains(&gap) {
                active[prev + 1..idx].fill(true);
            }
        }
        last_on = Some(idx);
    }
}

fn agc_plan(levels: &[f32]) -> AgcPlan {
    let mut sorted = levels.to_vec();
    sorted.sort_unstable_by(f32::total_cmp);
    let noise_floor = percentile(&sorted, 0.1);
    let speech_rms = percentile(&sorted, 0.9);
    if levels.len() <= BLOCK_FRAMES {
        let gate = noise_floor * SPEECH_GATE_MULT;
        let desired = (TARGET_RMS / speech_rms.max(f32::EPSILON)).clamp(1.0, MAX_GAIN);
        let mut active: Vec<bool> = levels
            .iter()
            .map(|&rms| rms > gate && rms > f32::EPSILON)
            .collect();
        bridge_internal_gaps(&mut active, BRIDGE_MAX_GAP);
        return AgcPlan {
            noise_floor,
            speech_rms,
            desired: vec![desired; levels.len()],
            active,
        };
    }

    // ЗАЧЕМ: на длинных записях громкий участник в начале завышает глобальный p90
    // и не даёт поднять тихую речь в хвосте — при отклонении > 20% от фона берём локальную цель.
    let global_desired = (TARGET_RMS / speech_rms.max(f32::EPSILON)).clamp(1.0, MAX_GAIN);
    let global_floor = if noise_floor > 1e-6 {
        noise_floor
    } else {
        let mut sorted_nz: Vec<f32> = levels.iter().copied().filter(|&x| x > 1e-6).collect();
        sorted_nz.sort_unstable_by(f32::total_cmp);
        if sorted_nz.is_empty() {
            0.0
        } else {
            percentile(&sorted_nz, 0.1)
        }
    };

    let mut blocks: Vec<(usize, usize)> = (0..levels.len())
        .step_by(BLOCK_FRAMES)
        .map(|s| (s, (s + BLOCK_FRAMES).min(levels.len())))
        .collect();
    if blocks.len() >= 2 {
        let last = blocks[blocks.len() - 1];
        if last.1 - last.0 < BLOCK_FRAMES / 4 {
            blocks.pop();
            if let Some(prev) = blocks.last_mut() {
                prev.1 = levels.len();
            }
        }
    }

    let mut active = vec![false; levels.len()];
    let mut anchors: Vec<(f32, f32)> = Vec::new();
    for (s, e) in blocks {
        let mut bsorted = levels[s..e].to_vec();
        bsorted.sort_unstable_by(f32::total_cmp);
        let bp10 = percentile(&bsorted, 0.1);
        let bp90 = percentile(&bsorted, 0.9);
        let bnoise = if global_floor > 0.0 && bp90 > global_floor * SPEECH_GATE_MULT {
            bp10.min(global_floor)
        } else {
            bp10
        };
        let bgate = bnoise * SPEECH_GATE_MULT;
        if bp90 > bgate && bp90 > f32::EPSILON {
            // Защита от пампинга Silero VAD: внутри речевого блока мягче порог и мост через короткие паузы.
            let active_gate = bnoise * ACTIVE_FLOOR_MULT;
            for i in s..e {
                active[i] = levels[i] > active_gate && levels[i] > f32::EPSILON;
            }
            let bdesired = if (bp90 - speech_rms).abs() <= speech_rms * 0.20 {
                global_desired
            } else {
                (TARGET_RMS / bp90).clamp(1.0, MAX_GAIN)
            };
            anchors.push(((s + e) as f32 * 0.5, bdesired));
        }
    }
    bridge_internal_gaps(&mut active, BRIDGE_MAX_GAP);

    let desired = if anchors.is_empty() {
        vec![1.0; levels.len()]
    } else {
        (0..levels.len())
            .map(|i| {
                let pos = i as f32 + 0.5;
                if pos <= anchors[0].0 {
                    anchors[0].1
                } else if pos >= anchors[anchors.len() - 1].0 {
                    anchors[anchors.len() - 1].1
                } else {
                    let k = anchors.partition_point(|&(c, _)| c < pos).saturating_sub(1);
                    let (c0, d0) = anchors[k];
                    let (c1, d1) = anchors[k + 1];
                    let t = ((pos - c0) / (c1 - c0).max(1.0)).clamp(0.0, 1.0);
                    d0 + (d1 - d0) * t
                }
            })
            .collect()
    };

    AgcPlan {
        noise_floor,
        speech_rms,
        desired,
        active,
    }
}

fn filtered_levels(samples: &[f32]) -> Vec<f32> {
    let mut filter = Biquad::high_pass(80.0, 16_000.0);
    samples
        .chunks(WINDOW)
        .map(|chunk| {
            let sum = chunk
                .iter()
                .map(|&x| {
                    let y = filter.push(x);
                    y * y
                })
                .sum::<f32>();
            (sum / chunk.len() as f32).sqrt()
        })
        .collect()
}

fn window_gain(plan: &AgcPlan, index: usize, position: usize, len: usize) -> f32 {
    let active = plan.active[index];
    let first = active && (index == 0 || !plan.active[index - 1]);
    let last = active && !plan.active.get(index + 1).copied().unwrap_or(false);
    let denominator = len.saturating_sub(1).max(1) as f32;
    let progress = position as f32 / denominator;
    let envelope = match (active, first, last) {
        (false, _, _) => 0.0,
        (true, true, true) => 1.0 - (2.0 * progress - 1.0).abs(),
        (true, true, false) => progress,
        (true, false, true) => 1.0 - progress,
        (true, false, false) => 1.0,
    };
    1.0 + (plan.desired[index] - 1.0) * envelope
}

fn stats_from(plan: &AgcPlan, mut gains: Vec<f32>, amplified: usize) -> AgcStats {
    gains.sort_unstable_by(f32::total_cmp);
    AgcStats {
        noise_floor: plan.noise_floor,
        speech_rms: plan.speech_rms,
        gain_p50: percentile(&gains, 0.5).max(1.0),
        gain_p95: percentile(&gains, 0.95).max(1.0),
        amplified_fraction: amplified as f32 / gains.len().max(1) as f32,
    }
}

fn analyze(samples: &[f32]) -> (AgcPlan, AgcStats) {
    let plan = agc_plan(&filtered_levels(samples));
    let mut gains = Vec::with_capacity(plan.active.len());
    let mut amplified = 0;
    for (index, chunk) in samples.chunks(WINDOW).enumerate() {
        let mut gain_squared = 0.0;
        for position in 0..chunk.len() {
            let gain = window_gain(&plan, index, position, chunk.len());
            gain_squared += gain * gain;
        }
        let applied_gain = (gain_squared / chunk.len() as f32).sqrt();
        amplified += usize::from(applied_gain > 1.01);
        gains.push(applied_gain);
    }
    let stats = stats_from(&plan, gains, amplified);
    (plan, stats)
}

/// Преданализ AGC без изменения сэмплов: amplified_fraction == 0.0 —
/// конвейер берёт исходный канал, усиленная копия не выделяется.
pub fn agc_analysis_16k(samples: &[f32]) -> (AgcPlan, AgcStats) {
    analyze(samples)
}

pub fn agc_apply_16k(samples: &mut [f32], plan: &AgcPlan) {
    let mut filter = Biquad::high_pass(80.0, 16_000.0);
    for (index, chunk) in samples.chunks_mut(WINDOW).enumerate() {
        let len = chunk.len();
        for (position, sample) in chunk.iter_mut().enumerate() {
            let filtered = filter.push(*sample);
            let gain = window_gain(plan, index, position, len);
            *sample = if gain > 1.0 {
                (filtered * gain).tanh()
            } else {
                filtered.clamp(-1.0, 1.0)
            };
        }
    }
}

pub fn agc_rms_16k(samples: &mut [f32]) -> AgcStats {
    let (plan, stats) = analyze(samples);
    agc_apply_16k(samples, &plan);
    stats
}

/// Коррекция гулкой дальней речи перед аварийным перераспознаванием сегмента.
pub fn far_field_clarity_16k(samples: &[f32]) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }
    let mut hp = Biquad::high_pass(120.0, 16_000.0);
    let mut eq_boom = Biquad::peaking_eq(240.0, 1.0, -10.0, 16_000.0);
    let mut eq_box = Biquad::peaking_eq(450.0, 1.5, -5.0, 16_000.0);
    let mut shelf = Biquad::high_shelf(1500.0, std::f32::consts::FRAC_1_SQRT_2, 8.0, 16_000.0);

    let mut out = Vec::with_capacity(samples.len());
    let mut peak = 0.0f32;
    for &raw in samples {
        let clean = if raw.is_finite() { raw } else { 0.0 };
        let y = shelf.push(eq_box.push(eq_boom.push(hp.push(clean))));
        peak = peak.max(y.abs());
        out.push(y);
    }

    let active_rms = if out.len() < WINDOW {
        (out.iter().map(|&x| x * x).sum::<f32>() / out.len().max(1) as f32).sqrt()
    } else {
        let mut frame_rms: Vec<f32> = out
            .chunks(WINDOW)
            .map(|c| (c.iter().map(|&x| x * x).sum::<f32>() / c.len().max(1) as f32).sqrt())
            .collect();
        frame_rms.sort_unstable_by(f32::total_cmp);
        percentile(&frame_rms, 0.9)
    };

    let gain = if active_rms > 1e-4 {
        (TARGET_RMS / active_rms).min(MAX_GAIN)
    } else {
        1.0
    };
    let soft_clip = gain * peak > 1.0;
    for sample in out.iter_mut() {
        let scaled = *sample * gain;
        *sample = if soft_clip {
            scaled.tanh()
        } else {
            scaled.clamp(-1.0, 1.0)
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms_of(samples: &[f32]) -> f32 {
        (samples.iter().map(|x| x * x).sum::<f32>() / samples.len().max(1) as f32).sqrt()
    }

    #[test]
    fn high_pass_attenuates_dc_and_preserves_1khz() {
        let mut dc_filter = Biquad::high_pass(80.0, 16_000.0);
        let dc_tail: Vec<f32> = (0..16_000)
            .map(|_| dc_filter.push(1.0))
            .skip(12_000)
            .collect();
        let dc_peak = dc_tail.iter().fold(0.0f32, |acc, &x| acc.max(x.abs()));
        assert!(dc_peak < 1e-3, "DC не подавлен: {dc_peak}");

        let mut tone_filter = Biquad::high_pass(80.0, 16_000.0);
        let tone_tail: Vec<f32> = (0..16_000)
            .map(|i| {
                let s = (std::f32::consts::TAU * 1_000.0 * i as f32 / 16_000.0).sin();
                tone_filter.push(s)
            })
            .skip(12_000)
            .collect();
        let tone_peak = tone_tail.iter().fold(0.0f32, |acc, &x| acc.max(x.abs()));
        assert!(tone_peak > 0.99, "тон 1 кГц ослаблен: {tone_peak}");
    }

    #[test]
    fn window_gain_envelopes_all_positions() {
        let plan = AgcPlan {
            noise_floor: 0.0,
            speech_rms: 0.02,
            desired: vec![5.0; 7],
            active: vec![false, true, false, true, true, true, false],
        };
        for (idx, pos, expected) in [
            (0, 2, 1.0),
            (1, 0, 1.0),
            (1, 2, 5.0),
            (1, 4, 1.0),
            (3, 0, 1.0),
            (3, 2, 3.0),
            (3, 4, 5.0),
            (4, 0, 5.0),
            (4, 2, 5.0),
            (4, 4, 5.0),
            (5, 0, 5.0),
            (5, 2, 3.0),
            (5, 4, 1.0),
        ] {
            let got = window_gain(&plan, idx, pos, 5);
            assert!(
                (got - expected).abs() < 1e-6,
                "({idx}, {pos}): {got} != {expected}"
            );
        }
    }

    #[test]
    fn agc_plan_merges_short_tail_block() {
        let mut short_tail = vec![0.001f32; 30];
        short_tail.extend(vec![0.1f32; 170]);
        short_tail.extend(vec![0.02f32; 10]);
        let merged = agc_plan(&short_tail);
        assert!(
            (merged.desired[209] - 1.0).abs() < 1e-6,
            "{:?}",
            merged.desired[209]
        );

        let mut full_tail = vec![0.001f32; 30];
        full_tail.extend(vec![0.1f32; 170]);
        full_tail.extend(vec![0.02f32; 60]);
        let split = agc_plan(&full_tail);
        assert!(
            (split.desired[259] - 5.0).abs() < 1e-6,
            "{:?}",
            split.desired[259]
        );
    }

    #[test]
    fn agc_bridges_brief_internal_dip_without_amplifying_outer_pauses() {
        let mut levels = vec![0.001f32; 250];
        levels[30..70].fill(0.02);
        levels[70..74].fill(0.0012);
        levels[74..120].fill(0.02);
        let plan = agc_plan(&levels);
        assert!(plan.active[70..74].iter().all(|&v| v));
        assert!(plan.active[..30].iter().all(|&v| !v));
        assert!(plan.active[120..].iter().all(|&v| !v));
    }

    #[test]
    fn far_field_clarity_attenuates_low_boom_and_boosts_presence() {
        let mut mixed = vec![0.0f32; 32_000];
        for (i, sample) in mixed.iter_mut().enumerate() {
            let t = i as f32 / 16_000.0;
            *sample = 0.02 * (std::f32::consts::TAU * 240.0 * t).sin()
                + 0.005 * (std::f32::consts::TAU * 2_500.0 * t).sin();
        }
        let low_only: Vec<f32> = (0..32_000)
            .map(|i| 0.02 * (std::f32::consts::TAU * 240.0 * i as f32 / 16_000.0).sin())
            .collect();
        let hi_only: Vec<f32> = (0..32_000)
            .map(|i| 0.02 * (std::f32::consts::TAU * 2_500.0 * i as f32 / 16_000.0).sin())
            .collect();

        let out_mixed = far_field_clarity_16k(&mixed);
        assert!(out_mixed.iter().all(|x| x.is_finite() && x.abs() <= 1.0));

        let mut hp = Biquad::high_pass(120.0, 16_000.0);
        let mut eq_boom = Biquad::peaking_eq(240.0, 1.0, -10.0, 16_000.0);
        let mut eq_box = Biquad::peaking_eq(450.0, 1.5, -5.0, 16_000.0);
        let mut shelf = Biquad::high_shelf(1500.0, std::f32::consts::FRAC_1_SQRT_2, 8.0, 16_000.0);
        let low_filtered: Vec<f32> = low_only
            .iter()
            .map(|&x| shelf.push(eq_box.push(eq_boom.push(hp.push(x)))))
            .collect();

        let mut hp2 = Biquad::high_pass(120.0, 16_000.0);
        let mut eq_boom2 = Biquad::peaking_eq(240.0, 1.0, -10.0, 16_000.0);
        let mut eq_box2 = Biquad::peaking_eq(450.0, 1.5, -5.0, 16_000.0);
        let mut shelf2 = Biquad::high_shelf(1500.0, std::f32::consts::FRAC_1_SQRT_2, 8.0, 16_000.0);
        let hi_filtered: Vec<f32> = hi_only
            .iter()
            .map(|&x| shelf2.push(eq_box2.push(eq_boom2.push(hp2.push(x)))))
            .collect();

        let low_gain = rms_of(&low_filtered[16_000..]) / rms_of(&low_only[16_000..]);
        let hi_gain = rms_of(&hi_filtered[16_000..]) / rms_of(&hi_only[16_000..]);
        assert!(low_gain < 0.4, "low_gain={low_gain}");
        assert!(hi_gain > 2.0, "hi_gain={hi_gain}");
        assert!(hi_gain / low_gain > 5.0);
    }
}
