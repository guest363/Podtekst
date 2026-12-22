use ort::value::TensorRef;

use super::accel::SessionProfile;
use super::session::OrtSession;

pub const VAD_WINDOW: usize = 512;
pub const VAD_CONTEXT: usize = 64;
const STATE_DIMS: [usize; 3] = [2, 1, 128];
// ~0.5 с тишины прогоняем через модель, чтобы LSTM и контекст перешли
// в состояние тишины; дальше inference пропускаем до полного сброса.
const SILENT_INFERENCE_WINDOWS: usize = 16;
const SILENT_RESET_WINDOWS: usize = 32;

enum SilenceAction {
    Process,
    Skip,
    Reset,
}

fn silence_action(silent_run: usize) -> SilenceAction {
    if silent_run <= SILENT_INFERENCE_WINDOWS {
        SilenceAction::Process
    } else if silent_run == SILENT_RESET_WINDOWS {
        SilenceAction::Reset
    } else {
        SilenceAction::Skip
    }
}

/// Счётчики решения VAD: без них не видно, почему модель «не увидела» речь —
/// цифровая тишина, сброс состояния LSTM или реальный низкий порог.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VadRunStats {
    pub windows: usize,
    pub silent_skip: usize,
    pub silent_infer: usize,
    pub resets: usize,
    pub non_finite: usize,
}

pub struct SileroVad {
    session: OrtSession,
    state: Vec<f32>,
    context: Vec<f32>,
    input: Vec<f32>,
    sample_rate: i64,
}

impl SileroVad {
    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        Ok(Self {
            session: OrtSession::load_with_profile(path, 1, SessionProfile::CpuOnly)?,
            state: vec![0.0; STATE_DIMS.iter().product()],
            context: vec![0.0; VAD_CONTEXT],
            input: vec![0.0; VAD_CONTEXT + VAD_WINDOW],
            sample_rate: 16000,
        })
    }

    pub fn reset(&mut self) {
        self.state.fill(0.0);
        self.context.fill(0.0);
    }

    pub fn process_window(&mut self, window: &[f32]) -> Result<f32, String> {
        if window.len() > VAD_WINDOW {
            return Err(format!(
                "VAD: окно {} сэмплов больше {VAD_WINDOW}",
                window.len()
            ));
        }
        let n = window.len();
        self.input.fill(0.0);
        self.input[..VAD_CONTEXT].copy_from_slice(&self.context);
        self.input[VAD_CONTEXT..VAD_CONTEXT + n].copy_from_slice(&window[..n]);

        // Контекст — последние 64 сэмпла реально поданного потока, без хвоста,
        // добитого нулями до окна модели: иначе короткое последнее окно
        // обнуляло бы контекст и следующий вызов терял конец фразы.
        let real_len = VAD_CONTEXT + n;
        self.context
            .copy_from_slice(&self.input[real_len - VAD_CONTEXT..real_len]);

        let sample_rate = [self.sample_rate];
        let input_val =
            TensorRef::from_array_view(([1usize, VAD_CONTEXT + VAD_WINDOW], self.input.as_slice()))
                .map_err(|e| e.to_string())?;
        let state_val = TensorRef::from_array_view((STATE_DIMS, self.state.as_slice()))
            .map_err(|e| e.to_string())?;
        let sr_val = TensorRef::from_array_view(([0usize; 0], sample_rate.as_slice()))
            .map_err(|e| e.to_string())?;
        let out = self
            .session
            .session_mut()
            .run(ort::inputs![
                "input" => input_val,
                "state" => state_val,
                "sr" => sr_val,
            ])
            .map_err(|e| e.to_string())?;
        let prob = out
            .get("output")
            .and_then(|v| v.try_extract_tensor::<f32>().ok())
            .and_then(|(_, d)| d.first().copied())
            .ok_or_else(|| "VAD: модель не вернула output".to_string())?;
        let next_state = out
            .get("stateN")
            .and_then(|v| v.try_extract_tensor::<f32>().ok())
            .map(|(_, s)| s)
            .filter(|s| s.len() == self.state.len())
            .ok_or_else(|| "VAD: модель не вернула stateN нужной длины".to_string())?;
        let state_ok = if next_state.iter().all(|x| x.is_finite()) {
            self.state.copy_from_slice(next_state);
            true
        } else {
            false
        };
        drop(out);
        // Нефинитное состояние отравляет LSTM до конца канала.
        if !prob.is_finite() || !state_ok {
            self.reset();
            return Ok(f32::NAN);
        }
        Ok(prob)
    }

    pub fn process_all(&mut self, samples: &[f32]) -> Result<Vec<f32>, String> {
        self.process_all_with(samples, |_, _| {})
    }

    /// То же с прогрессом и пропуском цифровой тишины. На слабом CPU один
    /// inference на окно 32 мс — главный тормоз часовых записей; окна полной
    /// тишины не отправляем в ONNX, а сразу считаем неречевыми.
    pub fn process_all_with<F>(&mut self, samples: &[f32], progress: F) -> Result<Vec<f32>, String>
    where
        F: FnMut(usize, usize),
    {
        self.process_all_with_stats(samples, progress)
            .map(|(probs, _)| probs)
    }

    pub fn process_all_with_stats<F>(
        &mut self,
        samples: &[f32],
        mut progress: F,
    ) -> Result<(Vec<f32>, VadRunStats), String>
    where
        F: FnMut(usize, usize),
    {
        self.reset();
        let chunks: Vec<&[f32]> = samples.chunks(VAD_WINDOW).collect();
        let total = chunks.len();
        let mut probs = Vec::with_capacity(total);
        let mut silent_run = 0usize;
        let mut stats = VadRunStats {
            windows: total,
            ..VadRunStats::default()
        };
        for (i, chunk) in chunks.into_iter().enumerate() {
            if super::is_digital_silence(chunk) {
                silent_run += 1;
                match silence_action(silent_run) {
                    SilenceAction::Process => {
                        // Вероятность известной цифровой тишины не нужна,
                        // но прогон обновляет state и context модели.
                        self.process_window(chunk)?;
                        stats.silent_infer += 1;
                    }
                    SilenceAction::Reset => {
                        self.reset();
                        stats.resets += 1;
                    }
                    SilenceAction::Skip => stats.silent_skip += 1,
                }
                probs.push(0.0);
            } else {
                silent_run = 0;
                let probability = self.process_window(chunk)?;
                if probability.is_finite() {
                    probs.push(probability);
                } else {
                    stats.non_finite += 1;
                    probs.push(0.0);
                }
            }
            if i % 256 == 0 || i + 1 == total {
                progress(i + 1, total);
            }
        }
        Ok((probs, stats))
    }
}

/// Сегментация по вероятностям VAD:
/// - двойной порог (гистерезис): `threshold` для старта, `neg_threshold` для продолжения
/// - симметричный паддинг `speech_pad_sec` вокруг сегмента
/// - фильтрация по `min_speech_sec`
/// - склейка соседних сегментов с паузой менее 400 мс
pub fn vad_segments_from_probs(
    probs: &[f32],
    threshold: f32,
    neg_threshold: f32,
    min_speech_sec: f32,
    min_silence_sec: f32,
    speech_pad_sec: f32,
) -> Vec<(f32, f32)> {
    let win_sec = VAD_WINDOW as f32 / 16000.0;
    let pad_windows = (speech_pad_sec / win_sec).round() as usize;
    let min_sil_windows = (min_silence_sec / win_sec).round() as usize;
    let mut raw_segs = Vec::new();
    let mut start: Option<usize> = None;
    let mut silence_run = 0usize;

    for (i, &p) in probs.iter().enumerate() {
        if let Some(s) = start {
            if p >= neg_threshold {
                silence_run = 0;
            } else {
                silence_run += 1;
                if silence_run >= min_sil_windows.max(1) {
                    let speech_end = i.saturating_sub(silence_run).saturating_add(1);
                    let a = s.saturating_sub(pad_windows);
                    let b = (speech_end + pad_windows).min(probs.len());
                    // Длину речи меряем без padding: с ним фильтр не срабатывал
                    // никогда (паддинг 2×0.25 с больше любого min_speech_sec).
                    if (speech_end.saturating_sub(s) as f32) * win_sec >= min_speech_sec {
                        raw_segs.push((a as f32 * win_sec, b as f32 * win_sec));
                    }
                    start = None;
                    silence_run = 0;
                }
            }
        } else if p >= threshold {
            start = Some(i);
            silence_run = 0;
        }
    }

    if let Some(s) = start {
        let a = s.saturating_sub(pad_windows);
        let b = probs.len();
        if (b.saturating_sub(s) as f32) * win_sec >= min_speech_sec {
            raw_segs.push((a as f32 * win_sec, b as f32 * win_sec));
        }
    }

    // Учитывает ±0.25 с паддинга выше: 0.25 с здесь даёт ~0.75 с суммарного порога паузы
    // и не склеивает короткие реплики разных дикторов через затяжное молчание.
    const MERGE_GAP_SEC: f32 = 0.25;
    let mut merged: Vec<(f32, f32)> = Vec::with_capacity(raw_segs.len());
    for (s, e) in raw_segs {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 + MERGE_GAP_SEC {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }

    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_action_boundaries() {
        let action = |n| match silence_action(n) {
            SilenceAction::Process => "process",
            SilenceAction::Skip => "skip",
            SilenceAction::Reset => "reset",
        };
        assert_eq!(action(0), "process");
        assert_eq!(action(16), "process");
        assert_eq!(action(17), "skip");
        assert_eq!(action(31), "skip");
        assert_eq!(action(32), "reset");
        assert_eq!(action(33), "skip");
    }

    #[test]
    fn segments_hysteresis() {
        let mut probs = vec![0.9f32; 31];
        probs.extend(vec![0.20; 3]);
        probs.extend(vec![0.9; 31]);
        let segs = vad_segments_from_probs(&probs, 0.30, 0.15, 0.12, 0.30, 0.25);
        assert_eq!(segs.len(), 1);
        assert!(segs[0].1 - segs[0].0 > 1.8);
    }

    #[test]
    fn minimum_speech_filters_padding_out() {
        // Один речевой кадр (32 мс) короче min_speech 0.12 с: паддинг не должен
        // превращать его в «сегмент речи».
        let mut probs = vec![0.0f32; 15];
        probs.push(0.9);
        probs.extend(vec![0.0; 15]);
        let segs = vad_segments_from_probs(&probs, 0.30, 0.15, 0.12, 0.30, 0.25);
        assert!(segs.is_empty(), "{segs:?}");

        let mut longer = vec![0.0f32; 15];
        longer.extend(vec![0.9; 6]);
        longer.extend(vec![0.0; 15]);
        let segs = vad_segments_from_probs(&longer, 0.30, 0.15, 0.12, 0.30, 0.25);
        assert_eq!(segs.len(), 1, "{segs:?}");
    }

    #[test]
    fn segments_include_padding_windows() {
        let mut probs = vec![0.0f32; 15];
        probs.extend(vec![0.9; 10]);
        probs.extend(vec![0.0; 25]);
        let segs = vad_segments_from_probs(&probs, 0.30, 0.15, 0.12, 0.30, 0.25);
        assert_eq!(segs.len(), 1);
        // 0.25 сек паддинг = ~8 окон с каждой стороны
        assert!(segs[0].0 <= (15.0 - 7.0) * 0.032);
        assert!(segs[0].1 >= (25.0 + 7.0) * 0.032);
    }
}
