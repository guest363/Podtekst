//! Общий потоковый писатель сырого аудио и измеритель уровня.
//!
//! Промежуточный формат — моно f32 little-endian: файл дописывается
//! непрерывно, поэтому жёсткая остановка не портит данные (в отличие от
//! WAV-контейнера с финализируемым заголовком). Итоговую дорожку
//! микрофона и системы собираем в стерео WAV при остановке записи.

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Async, Fft, FixedAsync, FixedSync, Resampler, SincInterpolationParameters};

#[derive(Debug, Default)]
pub struct LevelMeter {
    rms_milli: AtomicU32,
    peak_milli: AtomicU32,
}

impl LevelMeter {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Уровень 0..1 с запасом ×3.
    pub fn level_01(&self) -> f32 {
        let rms = self.rms_milli.load(Ordering::Relaxed) as f32 / 1000.0;
        (rms * 3.0).min(1.0)
    }

    /// Пик 0..1 — детектор «записана тишина».
    pub fn peak_01(&self) -> f32 {
        self.peak_milli.load(Ordering::Relaxed) as f32 / 1000.0
    }

    pub fn update(&self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        let mut sum = 0.0f64;
        let mut peak = 0.0f32;
        for &s in samples {
            sum += (s as f64) * (s as f64);
            if s.abs() > peak {
                peak = s.abs();
            }
        }
        let rms = (sum / samples.len() as f64).sqrt() as f32;
        self.rms_milli
            .store((rms * 1000.0) as u32, Ordering::Relaxed);
        self.peak_milli
            .fetch_max((peak * 1000.0) as u32, Ordering::Relaxed);
    }
}

pub struct RawWriter {
    inner: BufWriter<File>,
    /// Переиспользуемый байтовый буфер: запись идёт ~64 раза в секунду.
    buf: Vec<u8>,
    path: PathBuf,
}

impl RawWriter {
    pub fn create(path: &Path) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = File::create(path)?;
        Ok(Self {
            inner: BufWriter::new(file),
            buf: Vec::new(),
            path: path.to_path_buf(),
        })
    }

    pub fn write_samples(&mut self, samples: &[f32]) -> std::io::Result<()> {
        self.buf.clear();
        self.buf.reserve(samples.len() * 4);
        for &s in samples {
            self.buf.extend_from_slice(&s.to_le_bytes());
        }
        self.inner.write_all(&self.buf)
    }

    pub fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

pub fn read_raw_f32(path: &Path) -> std::io::Result<Vec<f32>> {
    let mut file = File::open(path)?;
    let frames = (file.metadata()?.len() / 4) as usize;
    let mut out = Vec::with_capacity(frames);
    let mut buf = [0u8; 64 * 1024];
    while out.len() < frames {
        let want = ((frames - out.len()) * 4).min(buf.len());
        file.read_exact(&mut buf[..want])?;
        f32le_to_samples(&buf[..want], &mut out);
    }
    Ok(out)
}

// ScreenCaptureKit отдаёт f32 LE; неполный хвост отбрасываем, чтобы не читать мусор.
pub fn f32le_to_samples(bytes: &[u8], out: &mut Vec<f32>) {
    let (chunks, _) = bytes.as_chunks::<4>();
    out.extend(chunks.iter().map(|c| f32::from_le_bytes(*c)));
}

pub fn s16le_to_f32_into(bytes: &[u8], out: &mut Vec<f32>) {
    out.clear();
    let (chunks, _) = bytes.as_chunks::<2>();
    out.extend(
        chunks
            .iter()
            .map(|c| i16::from_le_bytes(*c) as f32 / 32768.0),
    );
}

#[cfg(test)]
pub fn s16le_to_f32(bytes: &[u8]) -> Vec<f32> {
    let mut out = Vec::new();
    s16le_to_f32_into(bytes, &mut out);
    out
}

const STREAM_CHUNK: usize = 256;

// Отражение относительно края сохраняет константу и линейный тренд без скачка производной.
fn edge_sample(samples: &[f32], t: i128) -> f32 {
    let m = samples.len().saturating_sub(1) as i128;
    if m == 0 {
        return samples[0];
    }
    let period = 2 * m;
    let q = t.div_euclid(period);
    let r = t.rem_euclid(period);
    let value = if r <= m {
        samples[r as usize]
    } else {
        2.0 * samples[m as usize] - samples[(2 * m - r) as usize]
    };
    value + q as f32 * 2.0 * (samples[m as usize] - samples[0])
}

fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

/// Добивает разрыв PTS тишиной ровно один раз: метка конца сдвигается до
/// `pts` сразу, даже если самих кадров не было. Результат — число сэмплов
/// тишины для записи.
pub fn pad_to_pts(last_end: &mut Option<f64>, pts: f64, rate: u32) -> usize {
    let Some(last) = *last_end else {
        return 0;
    };
    let gap = pts - last;
    // Отрицательный скачок или разрыв больше 10 минут — новый клок
    // после переподключения/сна, не паддим.
    if !(0.0..=600.0).contains(&gap) {
        *last_end = None;
        return 0;
    }
    if gap <= 0.01 {
        return 0;
    }
    *last_end = Some(pts);
    (gap * f64::from(rate)) as usize
}

pub fn resample_to(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    if samples.is_empty() || from == to || from == 0 || to == 0 {
        return samples.to_vec();
    }
    let Ok(mut resampler) = Fft::<f32>::new(from as usize, to as usize, 256, 1, FixedSync::Both)
    else {
        return samples.to_vec();
    };
    let pad = resampler.input_frames_next();
    let pad_out = (pad as u128 * to as u128 / from as u128) as usize;
    let target_len = ((samples.len() as u128 * to as u128 / from as u128) as usize).max(1);
    let last_index = samples.len() as i128 - 1;
    let mut padded = Vec::with_capacity(samples.len() + 2 * pad);
    for k in (1..=pad).rev() {
        padded.push(edge_sample(samples, -(k as i128)));
    }
    padded.extend_from_slice(samples);
    for k in 1..=pad {
        padded.push(edge_sample(samples, last_index + k as i128));
    }
    let Ok(input) = InterleavedSlice::new(&padded, 1, padded.len()) else {
        return samples.to_vec();
    };
    let Ok(output) = resampler.process_all(&input, padded.len(), None) else {
        return samples.to_vec();
    };
    let data = output.take_data();
    let start = pad_out;
    let end = start + target_len;
    if end > data.len() {
        return samples.to_vec();
    }
    let mut data = data;
    data.truncate(end);
    data.drain(..start);
    data
}

fn process_chunk(
    inner: &mut Async<f32>,
    scratch: &mut [f32],
    input: &[f32],
    trim: &mut usize,
    out: &mut Vec<f32>,
    limit: Option<usize>,
) -> usize {
    let produced = inner.output_frames_next();
    if produced > scratch.len() {
        return 0;
    }
    let Ok(adapter_in) = InterleavedSlice::new(input, 1, input.len()) else {
        return 0;
    };
    let Ok(mut adapter_out) = InterleavedSlice::new_mut(&mut scratch[..produced], 1, produced)
    else {
        return 0;
    };
    let Ok((_, output_size)) = inner.process_into_buffer(&adapter_in, &mut adapter_out, None)
    else {
        return 0;
    };
    let mut start = 0;
    if *trim > 0 {
        let drop = (*trim).min(output_size);
        *trim -= drop;
        start = drop;
    }
    if start >= output_size {
        return 0;
    }
    let available = &scratch[start..output_size];
    let take = limit.map_or(available.len(), |l| l.min(available.len()));
    out.extend_from_slice(&available[..take]);
    take
}

/// Потоковый ресемплер для живого захвата: устройство отдаёт 44.1/48 кГц,
/// моделям нужно 16 кГц. Sinc-фильтр rubato подавляет частоты выше нового
/// Найквиста перед прореживанием, дробный шаг не даёт накопить дрейф за час записи.
pub struct StreamingResampler {
    inner: Async<f32>,
    pending: Vec<f32>,
    filled: usize,
    scratch: Vec<f32>,
    trim: usize,
    prime_in: usize,
    prime_out: usize,
    primed: bool,
    last_sample: Option<f32>,
    total_in: usize,
    emitted: usize,
    from: u64,
    to: u64,
}

impl StreamingResampler {
    pub fn new(from: u32, to: u32) -> Option<Self> {
        if from == 0 || to == 0 || from == to {
            return None;
        }
        let params = SincInterpolationParameters::default();
        let period_in = (from / gcd_u32(from, to)) as usize;
        // Ограничиваем прогрев для взаимно простых частот (иначе 16001->16000 греет целую секунду).
        let prime_in = if period_in > 2048 {
            params.sinc_len
        } else {
            period_in * params.sinc_len.div_ceil(period_in)
        };
        let prime_out = (prime_in as u128 * to as u128 / from as u128) as usize;
        let inner = Async::<f32>::new_sinc(
            to as f64 / from as f64,
            1.0,
            &params,
            STREAM_CHUNK,
            1,
            FixedAsync::Input,
        )
        .ok()?;
        let trim = inner.output_delay();
        let scratch_len = inner.output_frames_max();
        Some(Self {
            inner,
            pending: vec![0.0; STREAM_CHUNK],
            filled: 0,
            scratch: vec![0.0; scratch_len],
            trim,
            prime_in,
            prime_out,
            primed: false,
            last_sample: None,
            total_in: 0,
            emitted: 0,
            from: from as u64,
            to: to as u64,
        })
    }

    pub fn push(&mut self, input: &[f32]) -> Vec<f32> {
        let mut out = Vec::new();
        self.push_into(input, &mut out);
        out
    }

    pub fn push_into(&mut self, input: &[f32], out: &mut Vec<f32>) {
        out.clear();
        if input.is_empty() {
            return;
        }
        self.total_in += input.len();
        self.last_sample = input.last().copied();
        if !self.primed {
            self.primed = true;
            self.trim += self.prime_out;
            let first = input[0];
            self.feed_repeated(first, self.prime_in, out);
        }
        self.feed_input(input, out);
    }

    // Приминг истории sinc крайним сэмплом убирает краевой звон полки на старте и flush.
    fn feed_repeated(&mut self, value: f32, mut count: usize, out: &mut Vec<f32>) {
        while count > 0 {
            let take = (STREAM_CHUNK - self.filled).min(count);
            self.pending[self.filled..self.filled + take].fill(value);
            self.filled += take;
            count -= take;
            if self.filled == STREAM_CHUNK {
                self.filled = 0;
                let n = process_chunk(
                    &mut self.inner,
                    &mut self.scratch,
                    &self.pending,
                    &mut self.trim,
                    out,
                    None,
                );
                self.emitted += n;
            }
        }
    }

    fn feed_input(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let mut cursor = 0;
        while cursor < input.len() {
            if self.filled == 0 && input.len() - cursor >= STREAM_CHUNK {
                let chunk = &input[cursor..cursor + STREAM_CHUNK];
                cursor += STREAM_CHUNK;
                let n = process_chunk(
                    &mut self.inner,
                    &mut self.scratch,
                    chunk,
                    &mut self.trim,
                    out,
                    None,
                );
                self.emitted += n;
            } else {
                let take = (STREAM_CHUNK - self.filled).min(input.len() - cursor);
                self.pending[self.filled..self.filled + take]
                    .copy_from_slice(&input[cursor..cursor + take]);
                self.filled += take;
                cursor += take;
                if self.filled == STREAM_CHUNK {
                    self.filled = 0;
                    let n = process_chunk(
                        &mut self.inner,
                        &mut self.scratch,
                        &self.pending,
                        &mut self.trim,
                        out,
                        None,
                    );
                    self.emitted += n;
                }
            }
        }
    }

    /// Остаток потока при остановке: без него последний сэмпл апсемплинга теряется.
    pub fn flush(&mut self) -> Vec<f32> {
        let mut out = Vec::new();
        self.flush_into(&mut out);
        out
    }

    pub fn flush_into(&mut self, out: &mut Vec<f32>) {
        out.clear();
        let target = if self.total_in == 0 {
            0
        } else {
            ((self.total_in as u128 * self.to as u128 / self.from as u128) as usize).max(1)
        };
        let mut remaining = target.saturating_sub(self.emitted);
        if remaining > 0 && self.primed {
            let last = self.last_sample.unwrap_or(0.0);
            while remaining > 0 {
                let trim_before = self.trim;
                self.pending[self.filled..].fill(last);
                self.filled = 0;
                let got = process_chunk(
                    &mut self.inner,
                    &mut self.scratch,
                    &self.pending,
                    &mut self.trim,
                    out,
                    Some(remaining),
                );
                self.emitted += got;
                remaining -= got;
                if got == 0 && self.trim == trim_before {
                    break;
                }
            }
        }
        self.inner.reset();
        self.filled = 0;
        self.trim = self.inner.output_delay();
        self.total_in = 0;
        self.emitted = 0;
        self.primed = false;
        self.last_sample = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_roundtrip() {
        let dir = std::env::temp_dir().join(format!("mr-stream-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("t.f32");
        let mut w = RawWriter::create(&p).unwrap();
        w.write_samples(&[0.25, -0.5]).unwrap();
        w.flush().unwrap();
        let back = read_raw_f32(&p).unwrap();
        assert_eq!(back.len(), 2);
        assert!((back[0] - 0.25).abs() < 1e-6);
        assert!((back[1] + 0.5).abs() < 1e-6);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn level_meter_tracks_rms() {
        let m = LevelMeter::new();
        m.update(&[0.5, -0.5]);
        assert!(m.level_01() > 0.99);
        assert!((m.peak_01() - 0.5).abs() < 0.01);
    }

    #[test]
    fn s16_conversion() {
        let bytes = vec![0x00, 0x40, 0x00, 0xC0];
        let f = s16le_to_f32(&bytes);
        assert_eq!(f.len(), 2);
        assert!((f[0] - 0.5).abs() < 0.01 && (f[1] + 0.5).abs() < 0.01);
    }

    #[test]
    fn f32le_to_samples_ignores_incomplete_tail() {
        let bytes = [0x00, 0x00, 0x80, 0x3f, 0x00, 0x00, 0x00, 0xc0, 0xaa];
        let mut out = Vec::new();
        f32le_to_samples(&bytes, &mut out);
        assert_eq!(out.len(), 2);
        assert!((out[0] - 1.0).abs() < 1e-6);
        assert!((out[1] + 2.0).abs() < 1e-6);
    }

    #[test]
    fn pts_gap_pads_silence_once() {
        let mut last = Some(1.0);
        assert_eq!(pad_to_pts(&mut last, 1.5, 16_000), 8_000);
        // После пустого буфера метка уже на 1.5: тот же разрыв не добавляется повторно.
        assert!(pad_to_pts(&mut last, 1.51, 16_000) < 200);
        // Малый разрыв не трогает метку, большой (переподключение) её сбрасывает.
        let mut small = Some(2.0);
        assert_eq!(pad_to_pts(&mut small, 2.005, 16_000), 0);
        assert_eq!(small, Some(2.0));
        assert_eq!(pad_to_pts(&mut small, 700.0, 16_000), 0);
        assert_eq!(small, None);
        assert_eq!(pad_to_pts(&mut None, 5.0, 16_000), 0);
    }

    #[test]
    fn resample_48k_to_16k_and_zero_guard() {
        let s: Vec<f32> = (0..4800).map(|i| (i as f32 * 0.01).sin()).collect();
        let out = resample_to(&s, 48000, 16000);
        assert_eq!(out.len(), 1600);
        // Нулевые частоты (битый заголовок) не паникуют — возвращаем как есть.
        assert_eq!(resample_to(&s, 0, 16000).len(), s.len());
        assert_eq!(resample_to(&s, 48000, 0).len(), s.len());
    }

    #[test]
    fn length_contract_is_floor_with_nonzero_min() {
        let n = 44_101usize;
        let silence = vec![0.0f32; n];
        let expected = ((n as u128 * 16_000 / 44_100) as usize).max(1);
        assert_eq!(resample_to(&silence, 44_100, 16_000).len(), expected);
        assert_eq!(resample_to(&[0.0], 16_000, 8_000).len(), 1);
        assert_eq!(resample_to(&[0.0], 48_000, 16_000).len(), 1);
        let mut stream = StreamingResampler::new(44_100, 16_000).unwrap();
        let mut total = stream.push(&silence);
        total.extend(stream.flush());
        assert_eq!(total.len(), expected);
        for (rate, block, n) in [
            (48_000u32, 137usize, 999usize),
            (44_100, 480, 4_537),
            (8_000, 1, 100),
            (16_001, 4_096, 20_000),
        ] {
            let signal: Vec<f32> = (0..n).map(|i| (i as f32 * 0.01).sin()).collect();
            let mut resampler = StreamingResampler::new(rate, 16_000).unwrap();
            let mut out = Vec::new();
            let mut part = Vec::new();
            for chunk in signal.chunks(block) {
                resampler.push_into(chunk, &mut part);
                out.extend_from_slice(&part);
            }
            resampler.flush_into(&mut part);
            out.extend_from_slice(&part);
            let expected = ((n as u128 * 16_000 / rate as u128) as usize).max(1);
            assert_eq!(out.len(), expected, "{rate}/{block}/{n}");
            assert!(out.iter().all(|x| x.is_finite()));
        }
        assert!(StreamingResampler::new(16_000, 16_000).is_none());
        assert!(StreamingResampler::new(0, 16_000).is_none());
    }

    #[test]
    fn resample_downsampling_attenuates_aliasing_above_nyquist() {
        let high: Vec<f32> = (0..48_000)
            .map(|i| (std::f32::consts::TAU * 12_000.0 * i as f32 / 48_000.0).sin())
            .collect();
        let down_high = resample_to(&high, 48_000, 16_000);
        let mid_high = &down_high[200..down_high.len() - 200];
        let peak_high = mid_high.iter().map(|x| x.abs()).fold(0.0f32, f32::max);
        assert!(peak_high < 0.03, "алиасинг 12 кГц не подавлен: {peak_high}");

        let voice: Vec<f32> = (0..48_000)
            .map(|i| (std::f32::consts::TAU * 1_000.0 * i as f32 / 48_000.0).sin())
            .collect();
        let down_voice = resample_to(&voice, 48_000, 16_000);
        let mid_voice = &down_voice[200..down_voice.len() - 200];
        let peak_voice = mid_voice.iter().map(|x| x.abs()).fold(0.0f32, f32::max);
        assert!(
            peak_voice > 0.95,
            "полезный тон 1 кГц ослаблен: {peak_voice}"
        );
    }

    #[test]
    fn streaming_resampler_keeps_duration_and_level() {
        for (rate, chunk_len, level) in [
            (48_000, 480, 0.5f32),
            (44_100, 441, 0.25f32),
            (8_000, 80, 0.42f32),
        ] {
            let mut resampler = StreamingResampler::new(rate, 16_000).unwrap();
            let mut out = Vec::new();
            for _ in 0..100 {
                out.extend(resampler.push(&vec![level; chunk_len]));
            }
            out.extend(resampler.flush());
            assert_eq!(out.len(), 16_000, "{rate}");
            let max_err = out
                .iter()
                .map(|x| (*x - level).abs())
                .fold(0.0f32, f32::max);
            assert!(max_err < 1e-4, "{rate}: край/полка искажены: {max_err}");
        }
    }

    #[test]
    fn streaming_resampler_attenuates_aliasing_above_nyquist() {
        let high: Vec<f32> = (0..96_000)
            .map(|i| (std::f32::consts::TAU * 12_000.0 * i as f32 / 48_000.0).sin())
            .collect();
        let voice: Vec<f32> = (0..96_000)
            .map(|i| (std::f32::consts::TAU * 1_000.0 * i as f32 / 48_000.0).sin())
            .collect();
        for (signal, peak_high) in [(high, true), (voice, false)] {
            let mut resampler = StreamingResampler::new(48_000, 16_000).unwrap();
            let mut out = Vec::new();
            for chunk in signal.chunks(480) {
                out.extend(resampler.push(chunk));
            }
            out.extend(resampler.flush());
            let mid = &out[2_000..out.len() - 2_000];
            let peak = mid.iter().map(|x| x.abs()).fold(0.0f32, f32::max);
            if peak_high {
                assert!(peak < 0.03, "алиасинг 12 кГц не подавлен: {peak}");
            } else {
                assert!(peak > 0.95, "полезный тон 1 кГц ослаблен: {peak}");
            }
        }
    }

    #[test]
    fn streaming_resampler_is_monotonic_across_blocks() {
        let mut resampler = StreamingResampler::new(48_000, 16_000).expect("48k→16k");
        let mut out = Vec::new();
        for block in 0..100 {
            let start = block * 480;
            let samples: Vec<f32> = (0..480).map(|i| (start + i) as f32).collect();
            out.extend(resampler.push(&samples));
        }
        assert!(out.windows(2).all(|w| w[0] <= w[1] + 1e-3));
        assert!(out.first().copied().unwrap_or(0.0) < 2.0);
    }

    #[test]
    fn streaming_resampler_8k_to_16k_survives_one_sample_blocks() {
        let mut resampler = StreamingResampler::new(8_000, 16_000).expect("8k→16k");
        let mut out = Vec::new();
        for i in 0..100 {
            out.extend(resampler.push(&[i as f32 / 100.0]));
        }
        out.extend(resampler.flush());
        // Одиночный сэмпл не паникует и не теряется: 100 входов дают ~200 выходов.
        assert_eq!(out.len(), 200);
        assert!(out
            .iter()
            .all(|x| x.is_finite() && (-0.05..=1.05).contains(x)));
        // Внутри полосы sinc повторяет линейный сигнал; у краёв допустим звон фильтра.
        let max_err = out[16..170]
            .iter()
            .enumerate()
            .map(|(i, &value)| (value - (i + 17) as f32 * 0.005).abs())
            .fold(0.0f32, f32::max);
        assert!(max_err < 0.05, "отклонение от линейного сигнала: {max_err}");
        assert!(
            out[196..].iter().all(|x| (*x - 0.99).abs() < 0.03),
            "хвост flush не удержал последний сэмпл"
        );
    }

    #[test]
    fn streaming_resampler_boundaries_and_resample_to_agree() {
        let signal: Vec<f32> = (0..8_000)
            .map(|i| (std::f32::consts::TAU * 100.0 * i as f32 / 8_000.0).sin())
            .collect();
        let expected = resample_to(&signal, 8_000, 16_000);
        let mut whole = StreamingResampler::new(8_000, 16_000).expect("8k→16k");
        let mut whole_out = Vec::new();
        for chunk in signal.chunks(1_000) {
            whole_out.extend(whole.push(chunk));
        }
        whole_out.extend(whole.flush());
        let mut split = StreamingResampler::new(8_000, 16_000).expect("8k→16k");
        let mut split_out = Vec::new();
        let mut chunk = Vec::new();
        // Произвольные границы блоков не меняют поток.
        let mut offset = 0usize;
        for block in [1usize, 2, 255, 256, 257, 999, 3_000] {
            if offset >= signal.len() {
                break;
            }
            let end = (offset + block).min(signal.len());
            split.push_into(&signal[offset..end], &mut chunk);
            split_out.extend_from_slice(&chunk);
            offset = end;
        }
        if offset < signal.len() {
            split.push_into(&signal[offset..], &mut chunk);
            split_out.extend_from_slice(&chunk);
        }
        split.flush_into(&mut chunk);
        split_out.extend_from_slice(&chunk);
        assert_eq!(whole_out, split_out);
        assert_eq!(whole_out.len(), expected.len());
        let (lo, hi) = (700, expected.len() - 700);
        assert!(whole_out[lo..hi]
            .iter()
            .zip(&expected[lo..hi])
            .all(|(a, b)| (a - b).abs() < 0.06));
    }

    #[test]
    fn resample_8k_to_16k_preserves_linear_ramp_and_constant() {
        let ramp = [0.0f32, 1.0, 2.0, 3.0];
        let up = resample_to(&ramp, 8_000, 16_000);
        assert_eq!(up.len(), 8);
        for (index, &value) in up.iter().enumerate() {
            let expected = index as f32 * 0.5;
            assert!(
                (value - expected).abs() < 1e-3,
                "рамп[{index}] = {value}, ожидалось {expected}"
            );
        }

        let long_ramp: Vec<f32> = (0..1024).map(|i| i as f32).collect();
        let up_ramp = resample_to(&long_ramp, 8_000, 16_000);
        assert_eq!(up_ramp.len(), 2048);
        let max_err = up_ramp[200..up_ramp.len() - 200]
            .iter()
            .enumerate()
            .map(|(i, &value)| (value - (i + 200) as f32 * 0.5).abs())
            .fold(0.0f32, f32::max);
        assert!(max_err < 0.01, "линейный сигнал искажён: {max_err}");
        assert!((up_ramp[1024] - 512.0).abs() < 0.01);

        for (rate, len, expected_len) in [(8_000u32, 120usize, 240usize), (4_000, 120, 480)] {
            let constant = vec![0.42f32; len];
            let up_const = resample_to(&constant, rate, 16_000);
            assert_eq!(up_const.len(), expected_len);
            let max_err = up_const
                .iter()
                .map(|x| (x - 0.42).abs())
                .fold(0.0f32, f32::max);
            assert!(
                max_err < 1e-5,
                "{rate}: константа искажена на краях: {max_err}"
            );
        }

        let long_const = vec![0.42f32; 4096];
        let up_long = resample_to(&long_const, 8_000, 16_000);
        assert_eq!(up_long.len(), 8192);
        assert!(up_long.iter().all(|x| (x - 0.42).abs() < 1e-5));
    }

    #[test]
    fn resample_short_low_rate_clip_keeps_tone() {
        for (rate, freq, seconds) in [
            (4_000u32, 440.0f32, 0.1f32),
            (4_000, 440.0, 0.06),
            (8_000, 200.0, 0.1),
            (8_000, 440.0, 0.1),
        ] {
            let n = (seconds * rate as f32) as usize;
            let input: Vec<f32> = (0..n)
                .map(|i| 0.5 * (std::f32::consts::TAU * freq * i as f32 / rate as f32).sin())
                .collect();
            let out = resample_to(&input, rate, 16_000);
            let expected_len = ((n as u128 * 16_000 / rate as u128) as usize).max(1);
            assert_eq!(out.len(), expected_len, "{rate}");
            let error = |index: usize, value: f32| {
                let t = index as f32 / 16_000.0;
                (value - 0.5 * (std::f32::consts::TAU * freq * t).sin()).abs()
            };
            let rms = (out
                .iter()
                .enumerate()
                .map(|(i, &v)| error(i, v).powi(2))
                .sum::<f32>()
                / out.len() as f32)
                .sqrt();
            assert!(rms < 0.01, "{rate}/{freq}: rms={rms}");
            let max_all = out
                .iter()
                .enumerate()
                .map(|(i, &v)| error(i, v))
                .fold(0.0f32, f32::max);
            assert!(max_all < 0.2, "{rate}/{freq}: max={max_all}");
            let max_inner = out[64..out.len() - 64]
                .iter()
                .enumerate()
                .map(|(i, &v)| error(i + 64, v))
                .fold(0.0f32, f32::max);
            assert!(max_inner < 5e-3, "{rate}/{freq}: mid={max_inner}");
        }
    }
}
