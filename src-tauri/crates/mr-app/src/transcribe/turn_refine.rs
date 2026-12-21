use std::collections::HashMap;
use std::ops::Range;

use mr_ml::cosine_similarity;
use mr_ml::onnx::embed::EmbeddingExtractor;
use mr_ml::onnx::segmentation::Segmentation;

use super::clean_speech::SpeechSupport;
use super::diarize::acoustic_units::normalize_unit_rms;
use super::experiment::{self, Embedding};
use super::{SpeakerInfo, Utterance, WordConf};

const SAMPLE_RATE: f64 = 16_000.0;
const MIN_SHORT_SAMPLES: usize = 3_200;
const SHORT_MAX_SEC: f64 = 2.5;
const LONG_PAUSE_BREAK_SEC: f64 = 0.70;
const CLOSING_SEAM_MAX_SEC: f64 = 0.25;
const CLOSING_SEAM_LONG_PAUSE_MAX_SEC: f64 = 0.35;
const PUSH_OPENING_TAIL_SEAM_MAX_SEC: f64 = 0.25;
const SHORT_LEFT_MAX_SEC: f64 = 1.0;
const SHORT_LEFT_SEAM_MAX_SEC: f64 = 0.30;
const RAW_SHORT_FALLBACK_MAX_SEC: f64 = 0.85;
const BOUNDARY_MARGIN: f64 = 0.07;
const INTERIOR_MARGIN: f64 = 0.10;
const MIN_TARGET_SIM: f64 = 0.22;
const MAX_OVERLAP_SHARE: f64 = 0.35;

#[derive(Clone, Copy)]
enum VadMode {
    Strict,
    AllowShortRaw,
}

type Span = (Range<usize>, (f64, f64), f64, Option<String>);

/// Постобработка границ смены спикера и коротких реплик (0.2–2.5 с) по готовым центроидам:
/// не дробит AHC-кластеризацию короткими окнами, но ловит проглоченные ответы и отклеенные хвосты.
pub(super) fn refine_channel_turns(
    utterances: &mut Vec<Utterance>,
    samples: &[f32],
    infos: &[SpeakerInfo],
    voice_runs: &[Utterance],
    segmentation: Option<&Segmentation>,
    vad_probs: Option<&[f32]>,
    extractor: Option<&mut EmbeddingExtractor>,
) {
    if utterances.is_empty() {
        return;
    }
    let centroids: HashMap<&str, &[f64]> = infos
        .iter()
        .filter_map(|i| Some((i.name.as_str(), i.embedding.as_deref()?)))
        .filter(|(_, e)| !e.is_empty())
        .collect();
    if let Some(ext) = extractor.filter(|_| centroids.len() >= 2) {
        let sup = SpeechSupport {
            vad_probs,
            segmentation,
        };
        refine_short_sentences(utterances, samples, &centroids, sup, ext);
    }
    align_switch_boundaries(utterances, voice_runs);
}

pub(super) fn align_channel_turns(utterances: &mut Vec<Utterance>, voice_runs: &[Utterance]) {
    if !utterances.is_empty() {
        align_switch_boundaries(utterances, voice_runs);
    }
}

fn ends_terminal(word: &str) -> bool {
    word.trim_end_matches(['"', '\'', '»', '”', ')', ']'])
        .ends_with(['.', '!', '?', '…'])
}

fn is_sentence_break(prev: &str, next: &str) -> bool {
    let t = prev.trim_end_matches(['"', '\'', '»', '”', ')', ']']);
    ends_terminal(prev) || (t != "—" && t.ends_with('—')) || next.starts_with('—')
}

fn starts_lowercase(word: &str) -> bool {
    word.chars()
        .find(|c| c.is_alphabetic())
        .is_some_and(char::is_lowercase)
}

fn starts_continuation(word: &str) -> bool {
    let trimmed = word.trim_start_matches(['"', '\'', '«', '“']);
    trimmed.chars().next().is_some_and(|c| c.is_ascii_digit()) || starts_lowercase(trimmed)
}

fn word_gap(l: &WordConf, r: &WordConf) -> Option<f64> {
    (l.end_sec > l.start_sec && r.end_sec > r.start_sec).then(|| (r.start_sec - l.end_sec).max(0.0))
}

fn clean_run_owner<'a>(w: &WordConf, runs: &[&'a Utterance]) -> Option<&'a str> {
    let half = 0.5 * (w.end_sec - w.start_sec).max(0.0);
    let mut best: Option<&str> = None;
    for r in runs
        .iter()
        .filter(|r| half > 0.0 && r.end > w.start_sec && r.start < w.end_sec)
    {
        if (w.end_sec.min(r.end) - w.start_sec.max(r.start)).max(0.0) > half {
            if best.is_some_and(|n| n != r.speaker) {
                return None;
            }
            best = Some(r.speaker.as_str());
        }
    }
    best
}

fn join_words(words: &[WordConf]) -> String {
    let parts: Vec<&str> = words.iter().map(|w| w.w.as_str()).collect();
    parts.join(" ")
}

fn timed_bounds(words: &[WordConf]) -> Option<(f64, f64)> {
    let mut timed = words.iter().filter(|w| w.end_sec > w.start_sec);
    let first = timed.next()?;
    Some((first.start_sec, timed.next_back().unwrap_or(first).end_sec))
}

fn can_pull_closing_word(
    left: &Utterance,
    right: &Utterance,
    next_utt_start: Option<f64>,
    runs: &[&Utterance],
) -> bool {
    let (Some(prev), [first, rest @ ..]) = (left.words.last(), right.words.as_slice()) else {
        return false;
    };
    let Some(seam) = word_gap(prev, first) else {
        return false;
    };
    let (next_gap, ends_here) = match rest {
        [second, ..] => {
            let gap = word_gap(first, second).unwrap_or(0.0);
            (
                gap,
                is_sentence_break(&first.w, &second.w) || gap >= LONG_PAUSE_BREAK_SEC,
            )
        }
        [] => {
            let gap = next_utt_start.map_or(f64::INFINITY, |s| (s - first.end_sec).max(0.0));
            (
                gap,
                is_sentence_break(&first.w, "") || gap >= LONG_PAUSE_BREAK_SEC,
            )
        }
    };
    let max_seam = if next_gap >= LONG_PAUSE_BREAK_SEC && next_gap >= seam * 2.5 {
        CLOSING_SEAM_LONG_PAUSE_MAX_SEC
    } else {
        CLOSING_SEAM_MAX_SEC
    };
    if seam > max_seam
        || is_sentence_break(&prev.w, &first.w)
        || !ends_here
        || !starts_lowercase(&first.w)
    {
        return false;
    }
    let owner = clean_run_owner(first, runs);
    owner == Some(left.speaker.as_str())
        || (owner != Some(right.speaker.as_str()) && next_gap >= seam)
        || next_gap > seam + 0.08
}

fn can_push_opening_word(left: &Utterance, right: &Utterance, runs: &[&Utterance]) -> bool {
    let n = left.words.len();
    if n < 2 || right.words.is_empty() {
        return false;
    }
    let (prev, last, next) = (&left.words[n - 2], &left.words[n - 1], &right.words[0]);
    if !is_sentence_break(&prev.w, &last.w)
        || is_sentence_break(&last.w, &next.w)
        || last.w.starts_with('—')
        || !starts_lowercase(&next.w)
    {
        return false;
    }
    let Some(seam) = word_gap(last, next) else {
        return false;
    };
    let prev_gap = word_gap(prev, last).unwrap_or(0.0);
    let owner = clean_run_owner(last, runs);
    seam <= 0.25
        && (owner == Some(right.speaker.as_str())
            || (owner != Some(left.speaker.as_str()) && prev_gap > seam + 0.04)
            || (prev_gap >= 0.30 && prev_gap > seam + 0.15))
}

fn can_push_opening_tail(left: &Utterance, right: &Utterance, runs: &[&Utterance]) -> bool {
    let n = left.words.len();
    if n < 3 || right.words.is_empty() {
        return false;
    }
    let (before, first, last, next) = (
        &left.words[n - 3],
        &left.words[n - 2],
        &left.words[n - 1],
        &right.words[0],
    );
    if !is_sentence_break(&before.w, &first.w)
        || is_sentence_break(&first.w, &last.w)
        || first.w.starts_with('—')
        || !first.w.ends_with(',')
        || ends_terminal(&last.w)
        || !starts_continuation(&next.w)
        || next.w.starts_with('—')
    {
        return false;
    }
    if clean_run_owner(first, runs) == Some(left.speaker.as_str())
        || clean_run_owner(last, runs) == Some(left.speaker.as_str())
    {
        return false;
    }
    let Some(seam) = word_gap(last, next) else {
        return false;
    };
    seam <= PUSH_OPENING_TAIL_SEAM_MAX_SEC
}

fn can_move_short_left(left: &Utterance, right: &Utterance) -> bool {
    if left.words.is_empty()
        || left.words.len() > 2
        || right.words.len() < 2
        || left.end - left.start > SHORT_LEFT_MAX_SEC
    {
        return false;
    }
    if left
        .words
        .iter()
        .any(|w| ends_terminal(&w.w) || w.w.starts_with('—'))
    {
        return false;
    }
    let last = left.words.last().expect("непусто");
    let next = &right.words[0];
    if next.w.starts_with('—') || !starts_continuation(&next.w) {
        return false;
    }
    let Some(seam) = word_gap(last, next) else {
        return false;
    };
    seam <= SHORT_LEFT_SEAM_MAX_SEC
}

fn update_left_bounds(left: &mut Utterance) {
    left.text = join_words(&left.words);
    if let Some((_, end)) = timed_bounds(&left.words) {
        left.end = end.max(left.start + 0.01);
    }
}

fn update_right_bounds(right: &mut Utterance) {
    right.text = join_words(&right.words);
    if let Some((start, _)) = timed_bounds(&right.words) {
        right.start = start.min((right.end - 0.01).max(0.0));
    }
}

enum BoundaryAction {
    None,
    Pulled,
    DroppedRight,
    Pushed,
    MergedLeft,
}

fn align_switch_boundaries(utterances: &mut Vec<Utterance>, voice_runs: &[Utterance]) {
    let mut runs: Vec<&Utterance> = voice_runs
        .iter()
        .filter(|r| !r.speaker.is_empty() && r.end > r.start)
        .collect();
    runs.sort_by(|a, b| a.start.total_cmp(&b.start));
    let (mut pulled, mut pushed, mut merged_left, mut idx) = (0usize, 0usize, 0usize, 0usize);
    while idx + 1 < utterances.len() {
        let next_utt_start = utterances
            .get(idx + 2)
            .and_then(|u| timed_bounds(&u.words).map(|(s, _)| s).or(Some(u.start)));
        let action = {
            let (ls, rs) = utterances.split_at_mut(idx + 1);
            let (left, right) = (&mut ls[idx], &mut rs[0]);
            if left.speaker == right.speaker || left.speaker.is_empty() || right.speaker.is_empty()
            {
                BoundaryAction::None
            } else if can_move_short_left(left, right) {
                let moved = std::mem::take(&mut left.words);
                right.words.splice(0..0, moved);
                update_right_bounds(right);
                BoundaryAction::MergedLeft
            } else if can_pull_closing_word(left, right, next_utt_start, &runs) {
                left.words.push(right.words.remove(0));
                update_left_bounds(left);
                if right.words.is_empty() {
                    BoundaryAction::DroppedRight
                } else {
                    update_right_bounds(right);
                    BoundaryAction::Pulled
                }
            } else if can_push_opening_tail(left, right, &runs) {
                let tail = left.words.split_off(left.words.len() - 2);
                right.words.splice(0..0, tail);
                update_left_bounds(left);
                update_right_bounds(right);
                BoundaryAction::Pushed
            } else if can_push_opening_word(left, right, &runs) {
                right.words.insert(0, left.words.pop().expect("len >= 2"));
                update_left_bounds(left);
                update_right_bounds(right);
                BoundaryAction::Pushed
            } else {
                BoundaryAction::None
            }
        };
        match action {
            BoundaryAction::None => idx += 1,
            BoundaryAction::Pulled => {
                pulled += 1;
                idx += 1;
            }
            BoundaryAction::DroppedRight => {
                pulled += 1;
                utterances.remove(idx + 1);
            }
            BoundaryAction::Pushed => {
                pushed += 1;
                idx += 1;
            }
            BoundaryAction::MergedLeft => {
                merged_left += 1;
                utterances.remove(idx);
                idx = idx.saturating_sub(1);
            }
        }
    }
    if pulled > 0 || pushed > 0 || merged_left > 0 {
        log::debug!(
            target: "diar",
            pulled = pulled,
            pushed = pushed,
            merged_left = merged_left;
            "ev=diar.turn_refine_boundary"
        );
    }
}

fn split_utterance_sentences(u: &Utterance, prev: Option<&str>, next: Option<&str>) -> Vec<Span> {
    let margin = |l: bool, r: bool| {
        if l && r {
            INTERIOR_MARGIN
        } else {
            BOUNDARY_MARGIN
        }
    };
    if u.words.is_empty() {
        return vec![(
            0..0,
            (u.start, u.end),
            margin(prev == Some(&u.speaker), next == Some(&u.speaker)),
            None,
        )];
    }
    let n_words = u.words.len();
    let mut out = Vec::new();
    let mut start = 0usize;
    for k in 0..n_words {
        let at_end = k + 1 == n_words
            || is_sentence_break(&u.words[k].w, &u.words[k + 1].w)
            || word_gap(&u.words[k], &u.words[k + 1]).is_some_and(|g| g >= LONG_PAUSE_BREAK_SEC);
        if at_end {
            out.push((start..k + 1, (0.0, 0.0), BOUNDARY_MARGIN, None));
            start = k + 1;
        }
    }
    let n = out.len();
    for (i, sp) in out.iter_mut().enumerate() {
        let fallback = if n == 1 { (u.start, u.end) } else { (0.0, 0.0) };
        sp.1 = timed_bounds(&u.words[sp.0.clone()])
            .map_or(fallback, |(a, b)| (a.max(u.start), b.min(u.end)));
        sp.2 = margin(
            i > 0 || prev == Some(&u.speaker),
            i + 1 < n || next == Some(&u.speaker),
        );
    }
    out
}

fn extract_short_clean_audio(
    samples: &[f32],
    (start, end): (f64, f64),
    (min_b, max_b): (f64, f64),
    sup: SpeechSupport<'_>,
    vad_mode: VadMode,
) -> Option<Vec<f32>> {
    if end <= start || end - start > SHORT_MAX_SEC {
        return None;
    }
    let lo = (((start - 0.02).max(min_b).max(0.0) * SAMPLE_RATE) as usize).min(samples.len());
    let hi = (((end + 0.02).min(max_b) * SAMPLE_RATE) as usize).min(samples.len());
    let blocked = sup
        .segmentation
        .is_some_and(|s| s.overlap_share(lo, hi) > MAX_OVERLAP_SHARE);
    if hi.saturating_sub(lo) < MIN_SHORT_SAMPLES || blocked {
        return None;
    }
    let mut chunk = samples[lo..hi].to_vec();
    let mut clean = sup.retain_in_place(&mut chunk, lo);
    if clean < MIN_SHORT_SAMPLES && sup.vad_probs.is_some() {
        chunk.copy_from_slice(&samples[lo..hi]);
        clean = sup.retain_with_vad_pad(&mut chunk, lo, 2);
    }
    // Тихие короткие реплики (<= 0.85 с), выпавшие из Silero VAD, всё ещё
    // отфильтровываются по перекрытию PyAnnote и порогу RMS.
    if clean < MIN_SHORT_SAMPLES
        && sup.vad_probs.is_some()
        && matches!(vad_mode, VadMode::AllowShortRaw)
        && end - start <= RAW_SHORT_FALLBACK_MAX_SEC
    {
        chunk.copy_from_slice(&samples[lo..hi]);
        clean = SpeechSupport {
            vad_probs: None,
            segmentation: sup.segmentation,
        }
        .retain_in_place(&mut chunk, lo);
    }
    if clean < MIN_SHORT_SAMPLES {
        return None;
    }
    chunk.truncate(clean);
    let rms = (chunk.iter().map(|&x| x * x).sum::<f32>() / chunk.len() as f32).sqrt();
    if rms < 1e-4 {
        return None;
    }
    if experiment::current().embedding == Embedding::UnitNorm {
        normalize_unit_rms(&mut chunk);
    }
    Some(chunk)
}

struct CentroidScore<'a> {
    best: &'a str,
    cur_sim: f64,
    best_sim: f64,
}

fn score_centroid_switch<'a>(
    emb: &[f64],
    cur: &str,
    cs: &HashMap<&'a str, &[f64]>,
) -> Option<CentroidScore<'a>> {
    let cur_sim = cosine_similarity(emb, cs.get(cur)?);
    let (best, best_sim) = cs
        .iter()
        .filter(|&(&n, _)| n != cur)
        .map(|(&n, &c)| (n, cosine_similarity(emb, c)))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    Some(CentroidScore {
        best,
        cur_sim,
        best_sim,
    })
}

fn should_flip(score: &CentroidScore<'_>, margin: f64) -> bool {
    score.best_sim >= MIN_TARGET_SIM && score.best_sim - score.cur_sim >= margin
}

fn span_window(spans: &[Span], i: usize, utt_start: f64, utt_end: f64) -> (f64, f64) {
    let (s, e) = spans[i].1;
    let lo = spans
        .get(i.wrapping_sub(1))
        .filter(|p| i > 0 && p.1 .1 > 0.0 && s >= p.1 .1)
        .map_or(utt_start, |p| f64::midpoint(p.1 .1, s));
    let hi = spans
        .get(i + 1)
        .filter(|n| e > 0.0 && n.1 .0 >= e)
        .map_or(utt_end, |n| f64::midpoint(e, n.1 .0));
    (lo, hi)
}

fn refine_short_sentences(
    utterances: &mut Vec<Utterance>,
    samples: &[f32],
    centroids: &HashMap<&str, &[f64]>,
    sup: SpeechSupport<'_>,
    extractor: &mut EmbeddingExtractor,
) {
    let mut utt_spans = Vec::with_capacity(utterances.len());
    let mut cands = Vec::new();
    for (u_idx, u) in utterances.iter().enumerate() {
        let prev = (u_idx > 0).then(|| utterances[u_idx - 1].speaker.as_str());
        let next = utterances.get(u_idx + 1).map(|x| x.speaker.as_str());
        let spans = split_utterance_sentences(u, prev, next);
        if centroids.contains_key(u.speaker.as_str()) {
            let timed = u.words.iter().any(|w| w.end_sec > w.start_sec);
            let vad_mode = if timed {
                VadMode::AllowShortRaw
            } else {
                VadMode::Strict
            };
            for (i, sp) in spans.iter().enumerate() {
                let win = span_window(&spans, i, u.start, u.end);
                if let Some(audio) = extract_short_clean_audio(samples, sp.1, win, sup, vad_mode) {
                    cands.push((u_idx, i, sp.1, sp.2, audio));
                }
            }
        }
        utt_spans.push(spans);
    }
    let refs: Vec<&[f32]> = cands.iter().map(|c| c.4.as_slice()).collect();
    if refs.is_empty() {
        return;
    }
    let Ok(embs) = extractor.embed_batch_short(&refs) else {
        return;
    };
    let mut flipped = 0usize;
    for ((u_idx, s_idx, sp_bounds, margin_req, audio), emb_opt) in cands.iter().zip(embs.iter()) {
        if let Some(e) = emb_opt.as_deref() {
            let spk = &utterances[*u_idx].speaker;
            if let Some(sc) = score_centroid_switch(e, spk, centroids) {
                let flip = should_flip(&sc, *margin_req);
                log::debug!(
                    target: "diar",
                    start = sp_bounds.0,
                    end = sp_bounds.1,
                    cur = crate::logging::speaker_token(spk),
                    best = crate::logging::speaker_token(sc.best),
                    cur_sim = (sc.cur_sim * 1000.0).round() / 1000.0,
                    best_sim = (sc.best_sim * 1000.0).round() / 1000.0,
                    margin_req = *margin_req,
                    clean_sec = (audio.len() as f64 / SAMPLE_RATE * 100.0).round() / 100.0,
                    flipped = flip;
                    "ev=diar.turn_refine"
                );
                if flip {
                    utt_spans[*u_idx][*s_idx].3 = Some(sc.best.to_string());
                    flipped += 1;
                }
            }
        }
    }
    if flipped == 0 {
        return;
    }
    let mut out = Vec::with_capacity(utterances.len() + flipped);
    for (mut u, mut spans) in utterances.drain(..).zip(utt_spans) {
        if spans.iter().all(|s| s.3.is_none()) {
            out.push(u);
        } else if spans.len() == 1 {
            let new_speaker = spans
                .pop()
                .and_then(|s| s.3)
                .unwrap_or_else(|| u.speaker.clone());
            if new_speaker != u.speaker {
                u.speaker = new_speaker;
                u.silhouette = 0.0;
            }
            out.push(u);
        } else {
            let mut i = 0;
            while i < spans.len() {
                let spk = spans[i].3.as_deref().unwrap_or(&u.speaker).to_string();
                let mut j = i + 1;
                while j < spans.len() && spans[j].3.as_deref().unwrap_or(&u.speaker) == spk {
                    j += 1;
                }
                let words = u.words[spans[i].0.start..spans[j - 1].0.end].to_vec();
                let (lo, hi) = timed_bounds(&words).unwrap_or((u.start, u.end));
                let text = join_words(&words);
                let mut seg = Utterance {
                    speaker: spk,
                    text,
                    words,
                    ..u.clone()
                };
                if seg.speaker != u.speaker {
                    seg.silhouette = 0.0;
                }
                if i > 0 || seg.speaker != u.speaker {
                    seg.start = lo;
                }
                if j < spans.len() || seg.speaker != u.speaker {
                    seg.end = hi;
                }
                out.push(seg);
                i = j;
            }
        }
    }
    *utterances = out;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcribe::test_support::{utt, words};
    use mr_ml::onnx::vad::VAD_WINDOW;

    fn wu(s: f64, e: f64, spk: &str, items: &[(&str, f64, f64)]) -> Utterance {
        let mut u = utt(s, e, spk, None, "");
        u.words = words(items);
        u.text = join_words(&u.words);
        u
    }

    #[test]
    fn boundary_snap_and_long_pause_rules() {
        let w1 = [("короче,", 1.48, 1.95), ("так", 2.9, 3.2)];
        let w2 = [("когда", 6.0, 6.8), ("дальше", 6.85, 7.6)];
        let mut list = vec![
            wu(0.0, 2.0, "A", &[("что", 0.1, 0.4), ("сейчас", 0.5, 1.4)]),
            wu(1.45, 4.0, "B", &w1),
            wu(4.0, 6.2, "A", &[("работу?", 4.1, 5.2), ("Ну,", 5.76, 5.84)]),
            wu(6.0, 7.8, "B", &w2),
        ];
        align_switch_boundaries(&mut list, &[utt(4.0, 5.86, "A", None, "")]);
        assert_eq!(list[0].text, "что сейчас короче,");
        assert_eq!(list[1].text, "так");
        assert_eq!(list[2].text, "работу?");
        assert_eq!(list[3].text, "Ну, когда дальше");
        let mut cap = vec![
            wu(0.0, 3.2, "A", &[("слово", 0.1, 1.0), ("и", 2.1, 2.8)]),
            wu(2.85, 4.5, "B", &[("Да.", 2.87, 3.15), ("дальше", 3.4, 4.4)]),
        ];
        align_switch_boundaries(&mut cap, &[]);
        assert_eq!(cap[0].text, "слово и");
        assert_eq!(cap[1].text, "Да. дальше");
        let spans = split_utterance_sentences(&cap[0], None, Some("B"));
        assert_eq!(spans.len(), 2);
        assert_eq!((&spans[0].0, &spans[1].0), (&(0..1), &(1..2)));

        let mut single_tail = vec![
            wu(0.0, 0.8, "A", &[("первое", 0.1, 0.4), ("второе", 0.5, 0.8)]),
            wu(0.84, 1.35, "B", &[("финал.", 0.84, 1.35)]),
            wu(2.5, 3.6, "B", &[("Далее,", 2.5, 2.9), ("текст", 3.0, 3.5)]),
        ];
        align_switch_boundaries(&mut single_tail, &[]);
        assert_eq!(single_tail.len(), 2);
        assert_eq!(single_tail[0].text, "первое второе финал.");
        assert_eq!(single_tail[1].text, "Далее, текст");

        let mut seam_pulled = vec![
            wu(0.0, 1.0, "A", &[("слово1", 0.1, 0.5), ("слово2", 0.6, 1.0)]),
            wu(
                1.32,
                3.8,
                "B",
                &[("итог.", 1.32, 1.80), ("Далее", 3.30, 3.80)],
            ),
        ];
        align_switch_boundaries(&mut seam_pulled, &[]);
        assert_eq!(seam_pulled[0].text, "слово1 слово2 итог.");
        assert_eq!(seam_pulled[1].text, "Далее");

        let mut seam_kept = vec![
            wu(0.0, 1.0, "A", &[("слово1", 0.1, 0.5), ("слово2", 0.6, 1.0)]),
            wu(
                1.32,
                2.7,
                "B",
                &[("итог.", 1.32, 1.80), ("Далее", 2.20, 2.70)],
            ),
        ];
        align_switch_boundaries(&mut seam_kept, &[]);
        assert_eq!(seam_kept[0].text, "слово1 слово2");
        assert_eq!(seam_kept[1].text, "итог. Далее");
    }

    #[test]
    fn two_word_opening_tail_moves_to_next_speaker() {
        let mut list = vec![
            wu(
                0.0,
                1.1,
                "A",
                &[("фраза.", 0.1, 0.5), ("ну,", 0.6, 0.8), ("вот", 0.9, 1.1)],
            ),
            wu(
                1.2,
                2.4,
                "B",
                &[("продолжение", 1.2, 1.8), ("ещё", 1.9, 2.4)],
            ),
        ];
        align_switch_boundaries(&mut list, &[]);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].text, "фраза.");
        assert_eq!(list[1].text, "ну, вот продолжение ещё");
        assert_eq!(list[1].speaker, "B");
    }

    #[test]
    fn short_left_fragment_merges_with_continuation() {
        let mut one = vec![
            wu(0.1, 0.3, "A", &[("Ну,", 0.1, 0.3)]),
            wu(
                0.4,
                1.2,
                "B",
                &[("продолжение", 0.4, 0.8), ("фразы", 0.9, 1.2)],
            ),
        ];
        align_switch_boundaries(&mut one, &[]);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].speaker, "B");
        assert_eq!(one[0].text, "Ну, продолжение фразы");
        assert!((one[0].start - 0.1).abs() < 1e-9);

        let mut two = vec![
            wu(0.1, 0.7, "A", &[("ну,", 0.1, 0.3), ("вот", 0.5, 0.7)]),
            wu(0.8, 1.6, "B", &[("дальше", 0.8, 1.1), ("фраза", 1.2, 1.6)]),
        ];
        align_switch_boundaries(&mut two, &[]);
        assert_eq!(two.len(), 1);
        assert_eq!(two[0].text, "ну, вот дальше фраза");
    }

    #[test]
    fn natural_short_reply_not_moved() {
        let mut terminal = vec![
            wu(0.1, 0.4, "A", &[("Да.", 0.1, 0.4)]),
            wu(
                0.5,
                1.3,
                "B",
                &[("продолжение", 0.5, 0.9), ("фразы", 1.0, 1.3)],
            ),
        ];
        align_switch_boundaries(&mut terminal, &[]);
        assert_eq!(terminal.len(), 2);
        assert_eq!(terminal[0].text, "Да.");

        let mut gap = vec![
            wu(0.1, 0.3, "A", &[("Ну,", 0.1, 0.3)]),
            wu(
                0.8,
                1.6,
                "B",
                &[("продолжение", 0.8, 1.2), ("фразы", 1.3, 1.6)],
            ),
        ];
        align_switch_boundaries(&mut gap, &[]);
        assert_eq!(gap.len(), 2);
    }

    #[test]
    fn align_channel_turns_applies_without_short_refine() {
        let mut list = vec![
            wu(0.1, 0.3, "A", &[("Ну,", 0.1, 0.3)]),
            wu(
                0.4,
                1.2,
                "B",
                &[("продолжение", 0.4, 0.8), ("фразы", 0.9, 1.2)],
            ),
        ];
        align_channel_turns(&mut list, &[]);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].text, "Ну, продолжение фразы");
    }

    #[test]
    fn opening_tail_stays_when_voice_runs_own_it() {
        let mut list = vec![
            wu(
                0.0,
                1.1,
                "A",
                &[("фраза.", 0.1, 0.5), ("ну,", 0.6, 0.8), ("вот", 0.9, 1.1)],
            ),
            wu(
                1.2,
                2.4,
                "B",
                &[("продолжение", 1.2, 1.8), ("ещё", 1.9, 2.4)],
            ),
        ];
        let runs = vec![utt(0.6, 1.1, "A", None, "")];
        align_switch_boundaries(&mut list, &runs);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].text, "фраза. ну, вот");
        assert_eq!(list[1].text, "продолжение ещё");
    }

    #[test]
    fn short_left_chain_rechecks_previous_boundary() {
        let mut list = vec![
            wu(0.1, 0.8, "A", &[("ну,", 0.1, 0.3), ("вот", 0.5, 0.8)]),
            wu(1.0, 1.2, "B", &[("дальше", 1.0, 1.2)]),
            wu(
                1.3,
                2.0,
                "C",
                &[("продолжение", 1.3, 1.7), ("фразы", 1.8, 2.0)],
            ),
        ];
        align_switch_boundaries(&mut list, &[]);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].speaker, "C");
        assert_eq!(list[0].text, "ну, вот дальше продолжение фразы");
    }

    #[test]
    fn boundary_thresholds_are_inclusive() {
        let tail = |seam: f64| {
            let mut list = vec![
                wu(
                    0.0,
                    1.1,
                    "A",
                    &[("фраза.", 0.1, 0.5), ("ну,", 0.6, 0.8), ("вот", 0.9, 1.1)],
                ),
                wu(
                    1.1 + seam,
                    1.1 + seam + 1.0,
                    "B",
                    &[
                        ("дальше", 1.1 + seam, 1.1 + seam + 0.4),
                        ("ещё", 1.1 + seam + 0.5, 1.1 + seam + 1.0),
                    ],
                ),
            ];
            align_switch_boundaries(&mut list, &[]);
            list[0].text.clone()
        };
        assert_eq!(tail(0.25), "фраза.");
        assert_eq!(tail(0.2501), "фраза. ну, вот");

        let left = |dur: f64, seam: f64| {
            let mut list = vec![
                wu(0.0, dur, "A", &[("ну,", 0.0, dur)]),
                wu(
                    dur + seam,
                    dur + seam + 1.0,
                    "B",
                    &[
                        ("дальше", dur + seam, dur + seam + 0.4),
                        ("фраза", dur + seam + 0.5, dur + seam + 1.0),
                    ],
                ),
            ];
            align_switch_boundaries(&mut list, &[]);
            list.len()
        };
        assert_eq!(left(1.0, 0.10), 1);
        assert_eq!(left(1.0001, 0.10), 2);
        assert_eq!(left(0.2, 0.30), 1);
        assert_eq!(left(0.2, 0.3001), 2);
    }

    #[test]
    fn centroid_override_and_clean_audio_guards() {
        let cs = HashMap::from([("A", &[1.0, 0.0][..]), ("B", &[0.0, 1.0][..])]);
        let v = vec![0.66, (1.0f64 - 0.66 * 0.66).sqrt()];
        let sc = score_centroid_switch(&v, "A", &cs).expect("two speakers");
        assert_eq!(sc.best, "B");
        assert!(should_flip(&sc, BOUNDARY_MARGIN));
        assert!(!should_flip(&sc, INTERIOR_MARGIN));

        let wav = vec![0.1f32; 16_000];
        let seg = Segmentation {
            frames: vec![4; 40],
            windows: vec![],
        };
        let ov = SpeechSupport {
            vad_probs: None,
            segmentation: Some(&seg),
        };
        assert!(extract_short_clean_audio(
            &wav,
            (0.1, 0.45),
            (0.0, 1.0),
            ov,
            VadMode::AllowShortRaw
        )
        .is_none());

        let vad = vec![0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0];
        let w = VAD_WINDOW as f64 / SAMPLE_RATE;
        let sup = SpeechSupport {
            vad_probs: Some(&vad),
            segmentation: None,
        };
        let got = extract_short_clean_audio(
            &wav,
            (w * 1.5, w * 6.5),
            (0.0, w * 8.0),
            sup,
            VadMode::Strict,
        );
        assert!(got.is_some_and(|buf| buf.len() >= MIN_SHORT_SAMPLES));

        let zero_vad = vec![0.0; 128];
        let long_wav = vec![0.1f32; 48_000];
        let zero_sup = SpeechSupport {
            vad_probs: Some(&zero_vad),
            segmentation: None,
        };
        assert!(extract_short_clean_audio(
            &long_wav,
            (0.1, 0.40),
            (0.0, 3.0),
            zero_sup,
            VadMode::AllowShortRaw
        )
        .is_some_and(|buf| buf.len() >= MIN_SHORT_SAMPLES));
        assert!(extract_short_clean_audio(
            &long_wav,
            (0.1, 0.40),
            (0.0, 3.0),
            zero_sup,
            VadMode::Strict
        )
        .is_none());
        assert!(extract_short_clean_audio(
            &long_wav,
            (0.1, 1.10),
            (0.0, 3.0),
            zero_sup,
            VadMode::AllowShortRaw
        )
        .is_none());

        let no_sup = SpeechSupport {
            vad_probs: None,
            segmentation: None,
        };
        assert!(extract_short_clean_audio(
            &long_wav,
            (0.1, 2.35),
            (0.0, 3.0),
            no_sup,
            VadMode::Strict
        )
        .is_some());
        assert!(extract_short_clean_audio(
            &long_wav,
            (0.1, 2.70),
            (0.0, 3.0),
            no_sup,
            VadMode::Strict
        )
        .is_none());
    }
}
