use super::tokenize::unk_token_id;
use super::{CtcHypothesis, CtcWord};

/// Контракт входа не фиксирован экспортом модели: часть сборок отдаёт
/// softmax-вероятности, часть — лог-вероятности. Вероятности неотрицательны и
/// суммируются в 1; лог-вероятности всегда содержат отрицательные значения.
pub(super) fn to_log_row(row: &[f32]) -> Vec<f32> {
    let sum: f64 = row.iter().map(|&x| x as f64).sum();
    let non_negative = row.iter().all(|&x| x >= 0.0);
    if non_negative && (sum - 1.0).abs() <= 1e-3 {
        return row.iter().map(|&x| x.max(1e-12).ln()).collect();
    }
    // Для уже нормированных лог-вероятностей LSE = 0, поэтому повторный
    // log_softmax идемпотентен. Ветка «все ≤ 0 — значит уже лог» ошибалась
    // на сырых логитах с отрицательным максимумом.
    let lse = row.iter().fold(f32::NEG_INFINITY, |a, &x| log_add(a, x));
    row.iter().map(|x| x - lse).collect()
}

pub(super) fn log_add(a: f32, b: f32) -> f32 {
    if a == f32::NEG_INFINITY {
        return b;
    }
    if b == f32::NEG_INFINITY {
        return a;
    }
    let (m, d) = if a > b { (a, b - a) } else { (b, a - b) };
    m + (1.0 + d.exp()).ln()
}

pub(super) fn render_words(
    ids: &[i64],
    probs: &[f64],
    vocab: &[String],
    blank: usize,
) -> Vec<CtcWord> {
    render_words_timed(ids, probs, &[], vocab, blank).0
}

pub(super) type FrameSpan = Option<(usize, usize)>;

#[allow(clippy::too_many_arguments)]
fn flush_word(
    cur: &mut String,
    acc: &mut f64,
    n: &mut usize,
    start: &mut Option<usize>,
    end: &mut Option<usize>,
    words: &mut Vec<CtcWord>,
    spans: &mut Vec<FrameSpan>,
) {
    if cur.is_empty() {
        return;
    }
    words.push(CtcWord {
        text: cur.clone(),
        confidence: if *n > 0 { *acc / *n as f64 } else { 0.0 },
    });
    spans.push(match (*start, *end) {
        (Some(a), Some(b)) => Some((a, b)),
        _ => None,
    });
    cur.clear();
    *acc = 0.0;
    *n = 0;
    *start = None;
    *end = None;
}

/// `id_frames[k]` — `(первый, последний)` кадр CTC для `ids[k]`; пустой срез допустим
/// (бонусный beam не хранит кадры, времена тогда неизвестны).
fn render_words_timed(
    ids: &[i64],
    probs: &[f64],
    id_frames: &[(usize, usize)],
    vocab: &[String],
    blank: usize,
) -> (Vec<CtcWord>, Vec<FrameSpan>) {
    let mut words = Vec::new();
    let mut spans = Vec::new();
    let mut cur = String::new();
    let mut acc = 0.0;
    let mut n = 0usize;
    let mut start = None;
    let mut end = None;
    let mut skipped = 0usize;
    let unk_id = unk_token_id(vocab);
    for (k, &id) in ids.iter().enumerate() {
        if id as usize == blank {
            skipped += 1;
            continue;
        }
        if Some(id as usize) == unk_id {
            skipped += 1;
            flush_word(
                &mut cur, &mut acc, &mut n, &mut start, &mut end, &mut words, &mut spans,
            );
            continue;
        }
        let Some(piece) = vocab.get(id as usize) else {
            skipped += 1;
            continue;
        };
        if piece == " " {
            flush_word(
                &mut cur, &mut acc, &mut n, &mut start, &mut end, &mut words, &mut spans,
            );
            continue;
        }
        let frame = id_frames.get(k).copied();
        if piece.starts_with('▁') {
            flush_word(
                &mut cur, &mut acc, &mut n, &mut start, &mut end, &mut words, &mut spans,
            );
            start = frame.map(|(a, _)| a);
            cur.push_str(piece.strip_prefix('▁').unwrap_or(piece));
        } else {
            cur.push_str(piece);
            start = start.or_else(|| frame.map(|(a, _)| a));
        }
        end = frame.map(|(_, b)| b).or(end);
        // probs параллелен ids без blank/<unk> — их пропускает жадный декодер.
        acc += probs.get(k - skipped).copied().unwrap_or(0.0);
        n += 1;
    }
    flush_word(
        &mut cur, &mut acc, &mut n, &mut start, &mut end, &mut words, &mut spans,
    );
    (words, spans)
}

pub fn decode_ctc_greedy(logprobs: &[Vec<f32>], vocab: &[String], blank: usize) -> CtcHypothesis {
    decode_ctc_greedy_timed(logprobs, vocab, blank).0
}

pub fn decode_ctc_greedy_timed(
    logprobs: &[Vec<f32>],
    vocab: &[String],
    blank: usize,
) -> (CtcHypothesis, Vec<FrameSpan>) {
    decode_ctc_greedy_timed_penalized(logprobs, vocab, blank, 0.0)
}

pub fn decode_ctc_greedy_timed_penalized(
    logprobs: &[Vec<f32>],
    vocab: &[String],
    blank: usize,
    blank_penalty: f32,
) -> (CtcHypothesis, Vec<FrameSpan>) {
    let rows: Vec<Vec<f32>> = logprobs.iter().map(|row| to_log_row(row)).collect();
    decode_ctc_greedy_rows_penalized(&rows, vocab, blank, blank_penalty)
}

/// Жадный декодер по уже посчитанным лог-строкам: beam-ветка не должна
/// считать log-softmax по всем кадрам второй раз.
pub(super) fn decode_ctc_greedy_rows(
    rows: &[Vec<f32>],
    vocab: &[String],
    blank: usize,
) -> (CtcHypothesis, Vec<FrameSpan>) {
    decode_ctc_greedy_rows_penalized(rows, vocab, blank, 0.0)
}

pub(super) fn decode_ctc_greedy_rows_penalized(
    rows: &[Vec<f32>],
    vocab: &[String],
    blank: usize,
    blank_penalty: f32,
) -> (CtcHypothesis, Vec<FrameSpan>) {
    let mut ids = Vec::new();
    let mut probs = Vec::new();
    let mut id_frames: Vec<(usize, usize)> = Vec::new();
    let mut prev: i64 = -1;
    let unk_id = unk_token_id(vocab);
    for (frame, lp) in rows.iter().enumerate() {
        let (mut best, mut best_score) = (0usize, f32::NEG_INFINITY);
        for (i, &x) in lp.iter().enumerate() {
            let score = if i == blank { x - blank_penalty } else { x };
            if score > best_score {
                best_score = score;
                best = i;
            }
        }
        let id = best as i64;
        if best == blank {
            prev = id;
            continue;
        }
        if Some(best) == unk_id {
            ids.push(id);
            id_frames.push((frame, frame));
            prev = id;
            continue;
        }
        if id == prev {
            // Повтор финальной буквы расширяет конец слова до последнего её кадра.
            if let Some(span) = id_frames.last_mut() {
                span.1 = frame;
            }
            continue;
        }
        prev = id;
        ids.push(id);
        id_frames.push((frame, frame));
        // Уверенность берём из исходного лог-логита, чтобы штраф на blank не завышал conf.
        probs.push(lp[best].exp() as f64);
    }
    let (words, spans) = render_words_timed(&ids, &probs, &id_frames, vocab, blank);
    (
        CtcHypothesis {
            text: words
                .iter()
                .map(|w| w.text.clone())
                .collect::<Vec<_>>()
                .join(" "),
            words,
        },
        spans,
    )
}
