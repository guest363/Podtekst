use realfft::num_complex::Complex;
use realfft::RealFftPlanner;

const FRAME: usize = 1 << 14;

fn gcc_phat_curve(mic: &[f32], reference: &[f32]) -> Option<Vec<f32>> {
    let n = mic.len().min(reference.len());
    if n < FRAME {
        return None;
    }
    const SPECTRUM_LEN: usize = FRAME;
    const BINS: usize = SPECTRUM_LEN / 2 + 1;
    let mut planner = RealFftPlanner::<f32>::new();
    let forward = planner.plan_fft_forward(SPECTRUM_LEN);
    let inverse = planner.plan_fft_inverse(SPECTRUM_LEN);
    let mut acc = vec![Complex::new(0.0, 0.0); BINS];
    let mut csum = vec![Complex::new(0.0, 0.0); BINS];
    let mut den_d = vec![0.0f32; BINS];
    let mut den_x = vec![0.0f32; BINS];
    let mut d_time = vec![0.0f32; SPECTRUM_LEN];
    let mut x_time = vec![0.0f32; SPECTRUM_LEN];
    let mut d_spec = forward.make_output_vec();
    let mut x_spec = forward.make_output_vec();
    let mut scratch_forward = forward.make_scratch_vec();
    let mut scratch_inverse = inverse.make_scratch_vec();
    let mut curve = inverse.make_output_vec();
    let mut frames = 0usize;
    let mut accepted_bins = 0usize;
    let low = (400.0 * FRAME as f32 / 16000.0) as usize;
    let high = ((7800.0 * FRAME as f32 / 16000.0) as usize).min(SPECTRUM_LEN / 2);
    // Узкополосный VoIP отсекает спектр выше 4 кГц: знаменатель разреженности
    // ограничиваем речевой полосой, чтобы пустые 4–8 кГц не браковали валидное эхо.
    let voice_high = ((4000.0 * FRAME as f32 / 16000.0) as usize).min(high);
    for start in (0..=(n - FRAME)).step_by(FRAME) {
        d_time.copy_from_slice(&mic[start..start + FRAME]);
        x_time.copy_from_slice(&reference[start..start + FRAME]);
        forward
            .process_with_scratch(&mut d_time, &mut d_spec, &mut scratch_forward)
            .ok()?;
        forward
            .process_with_scratch(&mut x_time, &mut x_spec, &mut scratch_forward)
            .ok()?;
        if frame_power(&d_spec) < 1e-8 || frame_power(&x_spec) < 1e-8 {
            continue;
        }
        let mut max_mag = 0.0f32;
        for k in 1..SPECTRUM_LEN / 2 {
            max_mag = max_mag.max(d_spec[k].norm() * x_spec[k].norm());
        }
        let gate = max_mag * 0.01;
        let mut frame_bins = 0usize;
        for k in low..high {
            let dm = d_spec[k].norm_sqr();
            let cross = d_spec[k] * x_spec[k].conj();
            let m = cross.norm();
            if m <= gate || m == 0.0 {
                continue;
            }
            frame_bins += 1;
            acc[k] += cross / m;
            csum[k] += cross;
            den_d[k] += dm;
            den_x[k] += x_spec[k].norm_sqr();
        }
        if frame_bins > 0 {
            accepted_bins += frame_bins;
            frames += 1;
        }
    }
    if frames == 0 || accepted_bins < frames * (voice_high - low) / 20 {
        return None;
    }
    for k in low..high {
        let coh = csum[k].norm_sqr() / (den_d[k] * den_x[k] + 1e-12);
        acc[k] *= coh.min(1.0);
    }
    acc[0] = Complex::new(0.0, 0.0);
    acc[BINS - 1] = Complex::new(0.0, 0.0);
    inverse
        .process_with_scratch(&mut acc, &mut curve, &mut scratch_inverse)
        .ok()?;
    let scale = 1.0 / (SPECTRUM_LEN as f32 * frames as f32);
    Some(curve.into_iter().map(|x| x * scale).collect())
}

pub fn estimate(mic: &[f32], reference: &[f32], max_delay: usize) -> Option<(usize, f32)> {
    let curve = gcc_phat_curve(mic, reference)?;
    let search_end = max_delay.min(FRAME / 2);
    let vals = &curve[..search_end];
    let (best_idx, &peak) = vals
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .unwrap_or((0, &0.0));
    if peak <= 0.0 {
        return None;
    }
    let mean_abs = vals.iter().map(|v| v.abs()).sum::<f32>() / vals.len().max(1) as f32;
    Some((best_idx, peak / mean_abs.max(1e-9)))
}

/// Двусторонний GCC-PHAT у нулевого лага: ловит стереопару одного помещения даже при инверсии фазы.
pub fn near_zero_prominence(a: &[f32], b: &[f32], max_lag: usize) -> Option<(i32, f32)> {
    let curve = gcc_phat_curve(a, b)?;
    let baseline_end = 8_000.clamp(1, FRAME / 2);
    let mean_abs = curve[..baseline_end].iter().map(|v| v.abs()).sum::<f32>() / baseline_end as f32;
    let bound = max_lag.min(FRAME / 2 - 1);
    let mut best: Option<(i32, f32)> = None;
    for lag in 0..=bound {
        let pos_abs = curve[lag].abs();
        if best.is_none_or(|(_, prev)| pos_abs > prev) {
            best = Some((lag as i32, pos_abs));
        }
        if lag > 0 {
            let neg_abs = curve[FRAME - lag].abs();
            if best.is_none_or(|(_, prev)| neg_abs > prev) {
                best = Some((-(lag as i32), neg_abs));
            }
        }
    }
    best.filter(|&(_, peak)| peak > 0.0)
        .map(|(lag, peak)| (lag, peak / mean_abs.max(1e-9)))
}

fn frame_power(spectrum: &[Complex<f32>]) -> f32 {
    let n = (spectrum.len() - 1) * 2;
    let dc = spectrum[0].norm_sqr();
    let nyquist = spectrum[spectrum.len() - 1].norm_sqr();
    let middle: f32 = spectrum[1..spectrum.len() - 1]
        .iter()
        .map(Complex::norm_sqr)
        .sum();
    (dc + nyquist + 2.0 * middle) / n as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chirp(len: usize, f0: f32, f1: f32) -> Vec<f32> {
        let mut phase = 0.0f32;
        (0..len)
            .map(|i| {
                let f = f0 + (f1 - f0) * (i as f32 / len as f32);
                phase += std::f32::consts::TAU * f / 16000.0;
                phase.sin()
            })
            .collect()
    }

    #[test]
    fn finds_shifted_copy_of_reference() {
        let reference = chirp(FRAME * 3, 200.0, 4000.0);
        let near = chirp(FRAME * 3, 4100.0, 7000.0);
        let delay = 2400usize;
        let mut mic = vec![0.0f32; delay];
        mic.extend(reference[..reference.len() - delay].iter().copied());
        for (i, m) in mic.iter_mut().enumerate() {
            *m += 0.3 * near[i];
        }
        let (delay_found, prom) =
            estimate(&mic, &reference, 8000).expect("эхо должно быть найдено");
        assert!(
            (delay_found as i64 - delay as i64).abs() <= 2,
            "задержка {delay_found} вместо {delay}"
        );
        assert!(prom > 10.0, "проминентность {prom}");
    }

    #[test]
    fn uncorrelated_channels_have_no_confident_peak() {
        let reference = chirp(FRAME * 2, 200.0, 4000.0);
        let mut seed = 0x1234567890ABCDEFu64;
        let mut mic = Vec::with_capacity(FRAME * 2);
        for _ in 0..FRAME * 2 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            mic.push((seed >> 11) as f32 / (1u64 << 53) as f32 * 2.0 - 1.0);
        }
        if let Some((_, prom)) = estimate(&mic, &reference, 8000) {
            assert!(prom < 6.5, "проминентность {prom}");
        }
    }

    #[test]
    fn narrowband_hums_are_rejected() {
        for (f0, f1) in [(220.0, 225.0), (1000.0, 1005.0)] {
            let reference = chirp(FRAME * 2, f0, f1);
            let mut mic = vec![0.0f32; 1600];
            mic.extend(reference[..reference.len() - 1600].iter().copied());
            if let Some((_, prom)) = estimate(&mic, &reference, 8000) {
                assert!(prom < 6.5, "{f0}..{f1}: проминентность {prom}");
            }
        }
    }

    #[test]
    fn narrowband_voip_band_echo_is_detected() {
        let active_len = FRAME * 3;
        let bands = [
            (450.0, 680.0),
            (950.0, 1180.0),
            (1650.0, 1880.0),
            (2650.0, 2880.0),
        ];
        let mut reference = vec![0.0f32; active_len];
        for (f0, f1) in bands {
            let component = chirp(active_len, f0, f1);
            for (dst, src) in reference.iter_mut().zip(component) {
                *dst += 0.25 * src;
            }
        }
        // Хвост с внеполосным 100 Гц фоном (frame_power >= 1e-8, но 0 бинов в 400..7800 Гц)
        // ловит регрессию с накопленным счётчиком `bins` в условии инкремента `frames`.
        let tail = chirp(FRAME * 3, 100.0, 110.0);
        reference.extend(tail.into_iter().map(|s| s * 0.05));

        let delay = 1008usize;
        let mut mic = vec![0.0f32; delay];
        mic.extend(reference[..reference.len() - delay].iter().map(|s| s * 0.4));

        let (delay_found, prom) =
            estimate(&mic, &reference, 8000).expect("узкополосное VoIP-эхо должно находиться");
        assert!(
            (delay_found as i64 - delay as i64).abs() <= 2,
            "задержка {delay_found} вместо {delay}"
        );
        assert!(prom > 10.0, "проминентность {prom}");
    }

    #[test]
    fn near_zero_prominence_detects_inverted_polarity_small_lag() {
        let a = chirp(FRAME * 3, 200.0, 4000.0);
        let lag = 3usize;
        let mut b = vec![0.0f32; lag];
        b.extend(a[..a.len() - lag].iter().map(|&x| -0.6 * x));
        let (found_lag, prom) = near_zero_prominence(&a, &b, 32).expect("близкий лаг");
        assert!((found_lag - -(lag as i32)).abs() <= 1, "lag={found_lag}");
        assert!(prom > 20.0, "prom={prom}");
    }
}
