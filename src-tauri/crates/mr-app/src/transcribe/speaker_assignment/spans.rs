use std::collections::HashMap;

use mr_ml::onnx::segmentation::FRAME_SAMPLES;

use super::SpeakerSpan;

/// Окна перекрываются, а локальные метки шумят. Голосуем покадрово и
/// оставляем только устойчивые отрезки: иначе короткие ошибки PyAnnote
/// рвут реплику на десятки кусков.
pub(super) fn aggregate_spans(spans: &[SpeakerSpan]) -> Vec<SpeakerSpan> {
    let frame_sec = FRAME_SAMPLES as f64 / 16000.0;
    // Буферы отсчитываются от первого кадра, а не от нулевой секунды: для записи
    // в 2 ч разница — 225 тыс. кадров на каждую метку.
    let Some(origin) = spans
        .iter()
        .map(|span| (span.start.max(0.0) / frame_sec).floor() as usize)
        .min()
    else {
        return vec![];
    };
    let frames = spans
        .iter()
        .map(|s| (s.end / frame_sec).ceil() as usize)
        .max()
        .unwrap_or(0)
        .saturating_sub(origin);
    if frames == 0 {
        return vec![];
    }
    let mut labels: Vec<usize> = spans.iter().map(|s| s.label).collect();
    labels.sort_unstable();
    labels.dedup();
    let mut deltas: Vec<Vec<f32>> = vec![vec![0.0; frames + 1]; labels.len()];
    for span in spans {
        let start = ((span.start / frame_sec).floor() as usize)
            .saturating_sub(origin)
            .min(frames);
        let end = ((span.end / frame_sec).ceil() as usize)
            .saturating_sub(origin)
            .min(frames);
        if end <= start {
            continue;
        }
        let slot = labels.partition_point(|&label| label < span.label);
        deltas[slot][start] += 1.0;
        deltas[slot][end] -= 1.0;
    }
    let min_frames = ((1.0 / frame_sec).round() as usize).max(1);
    let mut counts = vec![0.0f32; labels.len()];
    let mut out = Vec::new();
    let mut run: Option<(usize, usize)> = None;
    for frame in 0..=frames {
        let mut winner = None;
        if frame < frames {
            for (slot, delta) in deltas.iter().enumerate() {
                counts[slot] += delta[frame];
            }
            for slot in 0..labels.len() {
                if counts[slot] > 0.0 && winner.is_none_or(|best| counts[slot] > counts[best]) {
                    winner = Some(slot);
                }
            }
        }
        if matches!((winner, run), (Some(slot), Some((current, _))) if slot == current) {
            continue;
        }
        if let Some((current, start)) = run {
            if frame - start >= min_frames {
                out.push(SpeakerSpan {
                    start: (origin + start) as f64 * frame_sec,
                    end: (origin + frame) as f64 * frame_sec,
                    label: labels[current],
                });
            }
        }
        run = winner.map(|slot| (slot, frame));
    }
    out
}

/// Для overlap берём входящий голос: именно он начинает новую реплику.
/// Локальные метки по кадрам окна. Для overlap-кадров берётся ближайший чистый
/// сосед; предвычисление убирает повторный поиск того же кадра.
pub(super) fn local_frames(classes: &[u8]) -> Vec<Option<usize>> {
    let mut next = vec![None; classes.len() + 1];
    for i in (0..classes.len()).rev() {
        next[i] = if (1..=3).contains(&classes[i]) {
            Some(classes[i] as usize - 1)
        } else {
            next[i + 1]
        };
    }
    let mut out = vec![None; classes.len()];
    let mut prev = None;
    for (i, &class) in classes.iter().enumerate() {
        if (1..=3).contains(&class) {
            prev = Some(class as usize - 1);
            out[i] = prev;
        } else if (4..=6).contains(&class) {
            let pair = match class {
                4 => (0, 1),
                5 => (0, 2),
                _ => (1, 2),
            };
            out[i] = next[i + 1]
                .filter(|local| *local == pair.0 || *local == pair.1)
                .or_else(|| prev.filter(|local| *local == pair.0 || *local == pair.1));
        }
    }
    out
}

pub(super) fn collect_spans(
    window: &mr_ml::onnx::segmentation::SegmentationWindow,
    locals: &[Option<usize>],
    assignment: &HashMap<usize, usize>,
    out: &mut Vec<SpeakerSpan>,
) {
    let mut i = 0;
    while i < window.classes.len() {
        let Some(local) = locals[i] else {
            i += 1;
            continue;
        };
        let Some(&label) = assignment.get(&local) else {
            i += 1;
            continue;
        };
        let start = i;
        i += 1;
        while i < window.classes.len()
            && locals[i] == Some(local)
            && assignment.get(&local) == Some(&label)
        {
            i += 1;
        }
        let to_sec = |frame: usize| (window.start_sample + frame * FRAME_SAMPLES) as f64 / 16000.0;
        out.push(SpeakerSpan {
            start: to_sec(start),
            end: to_sec(i),
            label,
        });
    }
}

/// Зона перекрытия не принадлежит ни одному прогону: слово в ней атрибутируется
/// только по прогону чистой речи задетого голоса, а не по доминированию покрытия.
pub(super) fn collect_voice_runs(
    window: &mr_ml::onnx::segmentation::SegmentationWindow,
    assignment: &HashMap<usize, usize>,
    out: &mut Vec<SpeakerSpan>,
) {
    let mut i = 0;
    while i < window.classes.len() {
        let class = window.classes[i];
        if !(1..=3).contains(&class) {
            i += 1;
            continue;
        }
        let Some(&label) = assignment.get(&(class as usize - 1)) else {
            i += 1;
            continue;
        };
        let start = i;
        i += 1;
        while i < window.classes.len() && window.classes[i] == class {
            i += 1;
        }
        let to_sec = |frame: usize| (window.start_sample + frame * FRAME_SAMPLES) as f64 / 16000.0;
        out.push(SpeakerSpan {
            start: to_sec(start),
            end: to_sec(i),
            label,
        });
    }
}
