use std::collections::{BTreeMap, HashSet};

use super::{Utterance, WordConf};

#[derive(Debug)]
struct DiarSegment {
    start: f64,
    end: f64,
    speaker: String,
    silhouette: f64,
}

#[derive(Debug)]
struct Node {
    center: f64,
    by_start: Vec<usize>,
    by_end: Vec<usize>,
    left: Option<Box<Node>>,
    right: Option<Box<Node>>,
}

impl Node {
    fn build(segments: &[DiarSegment], indices: Vec<usize>) -> Option<Box<Self>> {
        if indices.is_empty() {
            return None;
        }
        let mut endpoints = Vec::with_capacity(indices.len() * 2);
        for &i in &indices {
            endpoints.push(segments[i].start);
            endpoints.push(segments[i].end);
        }
        endpoints.sort_by(f64::total_cmp);
        let center = endpoints[endpoints.len() / 2];
        let mut crossing = Vec::new();
        let mut left = Vec::new();
        let mut right = Vec::new();
        for i in indices {
            let s = &segments[i];
            if s.start <= center && s.end >= center {
                crossing.push(i);
            } else if s.end < center {
                left.push(i);
            } else {
                right.push(i);
            }
        }
        let mut by_start = crossing.clone();
        by_start.sort_by(|&a, &b| segments[a].start.total_cmp(&segments[b].start));
        let mut by_end = crossing;
        by_end.sort_by(|&a, &b| segments[a].end.total_cmp(&segments[b].end));
        Some(Box::new(Self {
            center,
            by_start,
            by_end,
            left: Self::build(segments, left),
            right: Self::build(segments, right),
        }))
    }

    fn query<'a>(
        &self,
        segments: &'a [DiarSegment],
        start: f64,
        end: f64,
        visit: &mut impl FnMut(&'a DiarSegment),
    ) {
        if end < self.center {
            let stop = self.by_start.partition_point(|&i| segments[i].start <= end);
            for &i in &self.by_start[..stop] {
                visit(&segments[i]);
            }
            if let Some(left) = &self.left {
                left.query(segments, start, end, visit);
            }
        } else if start > self.center {
            let from = self.by_end.partition_point(|&i| segments[i].end < start);
            for &i in &self.by_end[from..] {
                visit(&segments[i]);
            }
            if let Some(right) = &self.right {
                right.query(segments, start, end, visit);
            }
        } else {
            for &i in &self.by_start {
                visit(&segments[i]);
            }
            if let Some(left) = &self.left {
                left.query(segments, start, end, visit);
            }
            if let Some(right) = &self.right {
                right.query(segments, start, end, visit);
            }
        }
    }
}

/// Интервальное дерево диаризации: построение O(N log N), запрос O(log N + K).
#[derive(Debug)]
pub(crate) struct DiarIntervalTree {
    segments: Vec<DiarSegment>,
    edges: Vec<f64>,
    root: Option<Box<Node>>,
}

impl DiarIntervalTree {
    pub(crate) fn new(utterances: &[Utterance]) -> Self {
        let segments: Vec<DiarSegment> = utterances
            .iter()
            .filter(|u| {
                u.start.is_finite() && u.end.is_finite() && u.end > u.start && !u.speaker.is_empty()
            })
            .map(|u| DiarSegment {
                start: u.start,
                end: u.end,
                speaker: u.speaker.clone(),
                silhouette: u.silhouette,
            })
            .collect();
        let root = Node::build(&segments, (0..segments.len()).collect());
        let mut edges = Vec::with_capacity(segments.len() * 2);
        for segment in &segments {
            edges.push(segment.start);
            edges.push(segment.end);
        }
        edges.sort_by(f64::total_cmp);
        Self {
            segments,
            edges,
            root,
        }
    }

    pub(crate) fn assign_dominant_speaker(&self, start: f64, end: f64) -> Option<(String, f64)> {
        let root = self.root.as_ref()?;
        let mut scores: BTreeMap<&str, (f64, f64)> = BTreeMap::new();
        root.query(&self.segments, start, end, &mut |s| {
            let overlap = (end.min(s.end) - start.max(s.start)).max(0.0);
            if overlap <= 0.0 {
                return;
            }
            let score = scores.entry(&s.speaker).or_default();
            score.0 += overlap;
            score.1 += s.silhouette * overlap;
        });
        scores
            .into_iter()
            .max_by(|a, b| a.1 .0.total_cmp(&b.1 .0))
            .map(|(speaker, (area, weighted))| {
                (speaker.to_string(), weighted / area.max(f64::EPSILON))
            })
    }

    fn extend_start_bound(&self, target: f64, current: f64, speaker: &str) -> f64 {
        let mut bound = target.min(current);
        if let Some(root) = &self.root {
            root.query(&self.segments, bound, current, &mut |s| {
                if s.speaker != speaker && s.end > bound && s.start < current {
                    bound = bound.max(s.end.min(current));
                }
            });
        }
        bound
    }

    fn extend_end_bound(&self, current: f64, target: f64, speaker: &str) -> f64 {
        let mut bound = target.max(current);
        if let Some(root) = &self.root {
            root.query(&self.segments, current, bound, &mut |s| {
                if s.speaker != speaker && s.start < bound && s.end > current {
                    bound = bound.min(s.start.max(current));
                }
            });
        }
        bound
    }

    fn snap_to_pause(&self, time: f64, window: f64) -> Option<f64> {
        let at = self.edges.partition_point(|&edge| edge < time);
        let mut best: Option<(f64, f64)> = None;
        if at > 0 {
            let edge = self.edges[at - 1];
            let distance = (edge - time).abs();
            if distance <= window {
                best = Some((distance, edge));
            }
        }
        if let Some(&edge) = self.edges.get(at) {
            let distance = (edge - time).abs();
            if distance <= window && best.is_none_or(|(d, _)| distance < d) {
                best = Some((distance, edge));
            }
        }
        best.map(|(_, edge)| edge)
    }
}

fn interpolate_word_bounds(
    words: &[&str],
    utt_start: f64,
    utt_end: f64,
    tree: Option<&DiarIntervalTree>,
) -> Vec<(f64, f64)> {
    let word_count = words.len();
    if word_count == 0 {
        return Vec::new();
    }
    let weights: Vec<f64> = words
        .iter()
        .map(|word| word.chars().count() as f64 + 1.0)
        .collect();
    let total: f64 = weights.iter().sum::<f64>().max(f64::EPSILON);
    // 20 мс — минимум, чтобы assign_dominant_speaker видел пересечение;
    // иначе кумулятивный пол даёт слова нулевой длины.
    let step = ((utt_end - utt_start) / word_count as f64).min(0.02);
    let mut bounds = Vec::with_capacity(word_count + 1);
    bounds.push(utt_start);
    let mut passed = 0.0;
    for (i, weight) in weights.iter().take(word_count - 1).enumerate() {
        passed += weight;
        let raw = utt_start + (utt_end - utt_start) * passed / total;
        let snapped = tree
            .and_then(|tree| tree.snap_to_pause(raw, 0.15))
            .unwrap_or(raw);
        let previous = *bounds.last().unwrap_or(&utt_start);
        // Резерв на оставшиеся слова: ранняя граница не должна съесть их время.
        let upper = (utt_end - (word_count - 1 - i) as f64 * step).max(utt_start);
        let lower = (previous + step).min(upper);
        let chosen = if snapped > lower { snapped } else { raw };
        bounds.push(chosen.clamp(lower, upper));
    }
    bounds.push(utt_end);
    bounds.windows(2).map(|w| (w[0], w[1])).collect()
}

pub(crate) fn resolve_word_bounds(
    words: &[&str],
    raw_words: &[WordConf],
    utt_start: f64,
    utt_end: f64,
) -> Vec<(f64, f64)> {
    let word_count = words.len();
    if word_count == 0 {
        return Vec::new();
    }
    let timed: Vec<Option<(f64, f64)>> = (0..word_count)
        .map(|i| {
            raw_words
                .get(i)
                .filter(|w| w.end_sec > w.start_sec)
                .map(|w| (w.start_sec, w.end_sec))
        })
        .collect();

    if timed.iter().any(Option::is_some) {
        let mut resolved: Vec<(f64, f64)> = vec![(0.0, 0.0); word_count];
        let mut i = 0;
        while i < word_count {
            if let Some(span) = timed[i] {
                resolved[i] = span;
                i += 1;
            } else {
                let start_idx = i;
                while i < word_count && timed[i].is_none() {
                    i += 1;
                }
                let end_idx = i;
                let left = if start_idx > 0 {
                    resolved[start_idx - 1].1
                } else {
                    utt_start
                };
                let right = if end_idx < word_count {
                    timed[end_idx].expect("завершается на Some").0
                } else {
                    utt_end
                };
                let count = (end_idx - start_idx) as f64;
                let span_len = (right - left).max(0.02 * count);
                let weights: Vec<f64> = (start_idx..end_idx)
                    .map(|k| words[k].chars().count() as f64 + 1.0)
                    .collect();
                let tot_w: f64 = weights.iter().sum::<f64>().max(f64::EPSILON);
                let mut cur = left;
                for (w_i, &w) in weights.iter().enumerate() {
                    let k = start_idx + w_i;
                    let dur = span_len * w / tot_w;
                    resolved[k] = (cur, cur + dur);
                    cur += dur;
                }
            }
        }
        resolved
    } else {
        interpolate_word_bounds(words, utt_start, utt_end, None)
    }
}

pub(crate) fn split_utterance_by_word_speakers(
    utterance: &Utterance,
    tree: &DiarIntervalTree,
) -> Vec<Utterance> {
    let words: Vec<&str> = utterance.text.split_whitespace().collect();
    if words.is_empty() || utterance.end <= utterance.start || tree.root.is_none() {
        return vec![utterance.clone()];
    }
    let word_count = words.len();
    let bounds: Vec<(f64, f64)> = if utterance
        .words
        .iter()
        .take(word_count)
        .any(|w| w.end_sec > w.start_sec)
    {
        resolve_word_bounds(&words, &utterance.words, utterance.start, utterance.end)
    } else {
        interpolate_word_bounds(&words, utterance.start, utterance.end, Some(tree))
    };
    let mut assigned = Vec::with_capacity(word_count);
    for (i, word) in words.into_iter().enumerate() {
        let (start, end) = bounds[i];
        let (speaker, silhouette) = tree
            .assign_dominant_speaker(start, end)
            .unwrap_or_else(|| (utterance.speaker.clone(), utterance.silhouette));
        let mut wc = utterance.words.get(i).cloned();
        if let Some(ref mut w) = wc {
            if w.end_sec <= w.start_sec {
                w.start_sec = (start * 1000.0).round() / 1000.0;
                w.end_sec = (end * 1000.0).round() / 1000.0;
            }
        }
        assigned.push((word, start, end, speaker, silhouette, wc));
    }

    let mut i = 0;
    while i < assigned.len() {
        let start = i;
        let speaker = assigned[i].3.clone();
        while i < assigned.len() && assigned[i].3 == speaker {
            i += 1;
        }
        let duration = assigned[i - 1].2 - assigned[start].1;
        if duration < 0.5 && start > 0 && assigned[start - 1].3 != speaker {
            let gap = assigned[start].1 - assigned[start - 1].2;
            let sentence_end = assigned[start - 1].0.ends_with(['.', '!', '?']);
            // Пунктуация не должна удерживать остров, если соседи — один
            // голос и оба стыка без паузы: это ошибка покадровой метки.
            let next = assigned.get(i);
            let next_gap = next.map_or(f64::INFINITY, |word| word.1 - assigned[i - 1].2);
            let same_neighbours = next.is_some_and(|word| word.3 == assigned[start - 1].3);
            if gap < 0.15 && (!sentence_end || (same_neighbours && next_gap < 0.15)) {
                let previous = assigned[start - 1].3.clone();
                for word in &mut assigned[start..i] {
                    word.3 = previous.clone();
                }
            }
        }
    }
    let mut out: Vec<Utterance> = Vec::new();
    for (word, start, end, speaker, silhouette, wc) in assigned {
        if let Some(last) = out.last_mut() {
            if last.speaker == speaker {
                let old_dur = (last.end - last.start).max(0.0);
                let new_dur = (end - start).max(0.0);
                last.silhouette = (last.silhouette * old_dur + silhouette * new_dur)
                    / (old_dur + new_dur).max(f64::EPSILON);
                last.end = end;
                last.text.push(' ');
                last.text.push_str(word);
                if let Some(w) = wc {
                    last.words.push(w);
                }
                continue;
            }
        }
        out.push(Utterance {
            start,
            end,
            speaker,
            channel: utterance.channel,
            text: word.to_string(),
            diarized: true,
            silhouette,
            words: wc.map(|w| vec![w]).unwrap_or_default(),
            ctc_used: utterance.ctc_used,
        });
    }
    // 0.25 с VAD-запас + ~0.25 с задержка char-CTC: сохраняем первый слог и хвост речи,
    // но не заходим на интервалы других спикеров и длинную тишину.
    const OUTER_BOUND_EXTEND_MAX_SEC: f64 = 0.50;
    if let Some(first) = out.first_mut() {
        if utterance.start < first.start {
            let target = utterance
                .start
                .max(first.start - OUTER_BOUND_EXTEND_MAX_SEC);
            first.start = tree.extend_start_bound(target, first.start, &first.speaker);
        }
    }
    if let Some(last) = out.last_mut() {
        if utterance.end > last.end {
            let target = utterance.end.min(last.end + OUTER_BOUND_EXTEND_MAX_SEC);
            last.end = tree.extend_end_bound(last.end, target, &last.speaker);
        }
    }
    out
}

/// Слово реплики, лежащее преимущественно вне прогонов её собственного голоса и
/// задевающее прогон другого голоса, — перекрывающая вставка второго диктора:
/// пословное покрытие оставляет её первому, отклеиваем в отдельную реплику.
pub(crate) fn detach_overlap_words(
    utterances: Vec<Utterance>,
    runs: &[Utterance],
) -> Vec<Utterance> {
    let voices: HashSet<&str> = runs.iter().map(|run| run.speaker.as_str()).collect();
    if voices.len() < 2 {
        return utterances;
    }
    let mut sorted: Vec<&Utterance> = runs.iter().collect();
    sorted.sort_by(|a, b| a.start.total_cmp(&b.start));
    let max_span = sorted
        .iter()
        .map(|run| (run.end - run.start).max(0.0))
        .fold(0.0, f64::max);
    let mut detached = 0usize;
    let mut out = Vec::with_capacity(utterances.len());
    for u in utterances {
        if !voices.contains(u.speaker.as_str()) {
            out.push(u);
            continue;
        }
        let mut word_speakers: Vec<&str> = Vec::with_capacity(u.words.len());
        let mut changed = false;
        for w in &u.words {
            match detaching_speaker(w, &u.speaker, &sorted, max_span) {
                Some(name) => {
                    log::debug!(
                        target: "diar",
                        word_start = w.start_sec,
                        word_end = w.end_sec,
                        utt_start = u.start,
                        utt_end = u.end,
                        from = crate::logging::speaker_token(&u.speaker),
                        to = crate::logging::speaker_token(name);
                        "ev=diar.overlap_detach_word"
                    );
                    word_speakers.push(name);
                    changed = true;
                    detached += 1;
                }
                None => word_speakers.push(u.speaker.as_str()),
            }
        }
        if !changed {
            out.push(u);
            continue;
        }
        let mut i = 0;
        while i < u.words.len() {
            let speaker = word_speakers[i].to_string();
            let start = i;
            i += 1;
            while i < u.words.len() && word_speakers[i] == speaker {
                i += 1;
            }
            let words = u.words[start..i].to_vec();
            let timed = |w: &WordConf| w.end_sec > w.start_sec;
            let start_sec = if start == 0 && speaker == u.speaker {
                u.start
            } else {
                words
                    .iter()
                    .find(|w| timed(w))
                    .map_or(u.start, |w| w.start_sec)
            };
            let end_sec = if i == u.words.len() && speaker == u.speaker {
                u.end
            } else {
                words
                    .iter()
                    .rev()
                    .find(|w| timed(w))
                    .map_or(u.end, |w| w.end_sec)
            };
            let text = words
                .iter()
                .map(|w| w.w.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            out.push(Utterance {
                start: start_sec,
                end: end_sec,
                speaker,
                channel: u.channel,
                text,
                diarized: u.diarized,
                silhouette: u.silhouette,
                words,
                ctc_used: u.ctc_used,
            });
        }
    }
    if detached > 0 {
        log::debug!(target: "diar", words = detached; "ev=diar.overlap_detach");
    }
    out
}

/// Отклеивается только слово на стыке прогонов: оно задевает прогон собственного
/// голоса (менее 50% себя) и прогон другого голоса, который продолжается после
/// слова — именно входящий голос начинает новую реплику. Слово целиком во
/// владении чужого прогона или у уже замолчавшего голоса — территория пословного
/// покрытия и кластеризации: шумные чистые прогоны PyAnnote не должны
/// перекидывать целые края реплик.
fn detaching_speaker<'a>(
    word: &WordConf,
    own: &str,
    runs: &[&'a Utterance],
    max_span: f64,
) -> Option<&'a str> {
    if word.end_sec <= word.start_sec {
        return None;
    }
    let overlap =
        |run: &Utterance| (word.end_sec.min(run.end) - word.start_sec.max(run.start)).max(0.0);
    let half = 0.5 * (word.end_sec - word.start_sec);
    let own_cover: f64 = runs
        .iter()
        .copied()
        .filter(|run| run.speaker == own)
        .map(overlap)
        .sum();
    if own_cover <= 0.0 || own_cover >= half {
        return None;
    }
    // Кандидат должен начинаться до конца слова и дотянуться до его начала;
    // нижняя граница отсекает прогоны, которые физически не перекрываются.
    let lo = runs.partition_point(|run| run.start < word.start_sec - max_span);
    let hi = runs.partition_point(|run| run.start < word.end_sec);
    if lo >= hi {
        return None;
    }
    let mut other: BTreeMap<&str, f64> = BTreeMap::new();
    for run in runs[lo..hi]
        .iter()
        .copied()
        .filter(|run| run.speaker != own && run.end >= word.end_sec)
    {
        let ov = overlap(run);
        if ov > 0.0 {
            *other.entry(run.speaker.as_str()).or_default() += ov;
        }
    }
    other
        .into_iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .filter(|&(_, other_cover)| {
            // Ранний старт чужого прогона не должен уводить пограничное слово:
            // нужен явный перевес над долей собственного голоса.
            const OTHER_MIN_SHARE: f64 = 0.60;
            other_cover >= (own_cover + other_cover) * OTHER_MIN_SHARE
        })
        .map(|(name, _)| name)
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{seg, utt as base_utt, word, words};
    use super::*;

    fn utt(start: f64, end: f64, speaker: &str, text: &str) -> Utterance {
        base_utt(start, end, speaker, None, text)
    }

    fn voice_run(start: f64, end: f64, speaker: &str) -> Utterance {
        let mut u = utt(start, end, speaker, "");
        u.silhouette = 0.0;
        u
    }

    #[test]
    fn dominant_speaker_uses_exact_overlap_area() {
        let tree = DiarIntervalTree::new(&[
            utt(0.0, 4.0, "A", "a"),
            utt(2.0, 8.0, "B", "b"),
            utt(10.0, 20.0, "C", "c"),
            utt(12.0, 14.0, "D", "d"),
        ]);
        assert_eq!(tree.assign_dominant_speaker(3.0, 5.0).unwrap().0, "B");
        assert_eq!(tree.assign_dominant_speaker(0.0, 1.0).unwrap().0, "A");
        assert_eq!(tree.assign_dominant_speaker(12.5, 13.0).unwrap().0, "D");
        assert!(tree.assign_dominant_speaker(30.0, 31.0).is_none());
    }

    #[test]
    fn utterance_splits_only_at_word_speaker_changes() {
        let tree = DiarIntervalTree::new(&[utt(0.0, 2.0, "A", "a"), utt(2.0, 4.0, "B", "b")]);
        let source = utt(0.0, 4.0, "unknown", "one two, three four");
        let out = split_utterance_by_word_speakers(&source, &tree);
        assert_eq!(out.len(), 2);
        assert_eq!(
            (out[0].text.as_str(), out[0].speaker.as_str()),
            ("one two,", "A")
        );
        assert_eq!(
            (out[1].text.as_str(), out[1].speaker.as_str()),
            ("three four", "B")
        );
        assert_eq!(out[0].end, out[1].start);
    }

    #[test]
    fn short_reply_after_pause_keeps_its_speaker() {
        let tree = DiarIntervalTree::new(&[
            utt(0.0, 4.0, "A", "a"),
            utt(4.25, 4.55, "B", "b"),
            utt(4.8, 6.2, "A", "a"),
        ]);
        let mut source = utt(
            0.0,
            6.2,
            "unknown",
            "первая фраза говорит да продолжение речи",
        );
        source.words = words(&[
            ("первая", 0.2, 0.7),
            ("фраза", 0.8, 1.3),
            ("говорит", 1.4, 1.9),
            ("да", 4.25, 4.55),
            ("продолжение", 4.8, 5.5),
            ("речи", 5.6, 6.0),
        ]);
        let out = split_utterance_by_word_speakers(&source, &tree);
        assert!(
            out.iter()
                .any(|u| u.speaker == "B" && u.text.contains("да")),
            "короткий ответ после паузы потерял спикера: {out:?}"
        );
    }

    #[test]
    fn punctuated_one_word_island_between_same_speaker_is_reattached() {
        let tree = DiarIntervalTree::new(&[
            utt(0.0, 4.0, "A", "a"),
            utt(4.0, 4.36, "B", "b"),
            utt(4.36, 6.2, "A", "a"),
        ]);
        let mut source = utt(
            0.0,
            6.2,
            "unknown",
            "фраза контроля. Относительно маленький",
        );
        source.words = words(&[
            ("фраза", 2.6, 3.0),
            ("контроля.", 3.5, 4.0),
            ("Относительно", 4.0, 4.36),
            ("маленький", 4.36, 5.0),
        ]);
        let out = split_utterance_by_word_speakers(&source, &tree);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].speaker, "A");
        assert!(out[0].text.contains("Относительно"), "{out:?}");
    }

    #[test]
    fn ctc_word_times_override_proportional_bounds() {
        let tree = DiarIntervalTree::new(&[utt(0.0, 2.0, "A", "a"), utt(2.0, 4.0, "B", "b")]);
        let mut source = utt(0.0, 4.0, "unknown", "раз два три");
        source.words = words(&[("раз", 0.2, 1.8), ("два", 2.2, 2.8), ("три", 3.0, 3.5)]);
        let out = split_utterance_by_word_speakers(&source, &tree);
        assert_eq!(out.len(), 2);
        assert_eq!(
            (out[0].text.as_str(), out[0].speaker.as_str()),
            ("раз", "A")
        );
        assert_eq!(
            (out[1].text.as_str(), out[1].speaker.as_str()),
            ("два три", "B")
        );
        assert!((out[0].end - 1.8).abs() < 1e-6);
        assert!((out[1].start - 2.2).abs() < 1e-6);
    }

    #[test]
    fn single_word_and_empty_tree_preserve_speaker() {
        let tree = DiarIntervalTree::new(&[utt(0.0, 2.0, "A", "a")]);
        let single = split_utterance_by_word_speakers(&utt(0.0, 2.0, "", "yes"), &tree);
        assert_eq!(single.len(), 1);
        assert_eq!(
            (single[0].speaker.as_str(), single[0].text.as_str()),
            ("A", "yes")
        );
        assert!(single[0].diarized);

        let source = utt(0.0, 4.0, "A", "one two");
        let preserved = split_utterance_by_word_speakers(&source, &DiarIntervalTree::new(&[]));
        assert_eq!(preserved.len(), 1);
        assert_eq!(
            (preserved[0].text.as_str(), preserved[0].speaker.as_str()),
            (source.text.as_str(), source.speaker.as_str())
        );
    }

    #[test]
    fn uneven_words_and_pause_snap_shape_word_boundaries() {
        let tree = DiarIntervalTree::new(&[utt(0.0, 1.5, "A", "a"), utt(1.5, 4.0, "B", "b")]);
        let source = utt(0.0, 4.0, "unknown", "а длинноеслово");
        let out = split_utterance_by_word_speakers(&source, &tree);
        assert_eq!(out.len(), 2);
        assert_eq!(
            (out[0].speaker.as_str(), out[1].speaker.as_str()),
            ("A", "B")
        );
        assert!(out[0].end < 1.0, "короткое слово не должно занять 2 с");
        assert_eq!(out[1].end, source.end);

        let snap_tree = DiarIntervalTree::new(&[utt(0.0, 0.5, "A", "a"), utt(0.5, 4.0, "B", "b")]);
        let snapped = split_utterance_by_word_speakers(&source, &snap_tree);
        assert_eq!(snapped.len(), 2);
        assert_eq!(
            (snapped[0].speaker.as_str(), snapped[0].text.as_str()),
            ("A", "а")
        );
        assert!((snapped[0].end - 0.5).abs() < 0.01, "{}", snapped[0].end);
        assert_eq!(snapped[1].text, "длинноеслово");
    }

    #[test]
    fn tight_word_boundaries_keep_positive_duration() {
        let long = "x".repeat(96);
        let cases = [
            (
                vec![utt(0.0, 0.3, "A", "a"), utt(0.3, 10.0, "B", "b")],
                utt(0.0, 10.0, "unknown", &format!("а б {long}")),
            ),
            (
                vec![utt(0.0, 0.03, "A", "a"), utt(0.03, 0.06, "B", "b")],
                utt(0.0, 0.06, "unknown", "а б в г д е"),
            ),
        ];
        for (intervals, source) in cases {
            let out = split_utterance_by_word_speakers(&source, &DiarIntervalTree::new(&intervals));
            assert!(out.iter().all(|u| u.end > u.start), "{out:?}");
            let joined = out
                .iter()
                .map(|u| u.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            assert_eq!(joined, source.text);
        }
    }

    #[test]
    fn pause_snap_picks_nearest_edge_binary_search() {
        let tree = DiarIntervalTree::new(&[
            utt(0.0, 0.4, "A", "a"),
            utt(0.4, 1.0, "B", "b"),
            utt(1.0, 3.0, "C", "c"),
        ]);
        assert_eq!(tree.snap_to_pause(0.42, 0.15), Some(0.4));
        assert_eq!(tree.snap_to_pause(0.98, 0.15), Some(1.0));
        assert_eq!(tree.snap_to_pause(0.7, 0.15), None);
    }

    #[test]
    fn partial_ctc_interpolates_missing_and_keeps_boundary_speaker() {
        let tree = DiarIntervalTree::new(&[utt(0.0, 3.0, "A", "a"), utt(3.0, 6.0, "B", "b")]);
        let mut source = utt(0.0, 6.0, "unknown", "первое второе третье четвертое");
        let mut untimed = word("второе", 0.0, 0.0);
        untimed.conf = 0.0;
        untimed.needs_review = true;
        source.words = vec![
            word("первое", 0.5, 1.2),
            untimed,
            word("третье", 2.2, 2.8),
            word("четвертое", 3.2, 3.8),
        ];
        let out = split_utterance_by_word_speakers(&source, &tree);
        assert_eq!(out.len(), 2);
        assert_eq!(
            (out[0].text.as_str(), out[0].speaker.as_str()),
            ("первое второе третье", "A")
        );
        assert_eq!(
            (out[1].text.as_str(), out[1].speaker.as_str()),
            ("четвертое", "B")
        );
    }

    #[test]
    fn overlapped_word_detaches_to_second_voice() {
        let runs = vec![voice_run(0.0, 2.3, "A"), voice_run(2.5, 4.0, "B")];
        let mut source = utt(0.0, 3.0, "A", "раз два три");
        source.words = words(&[("раз", 0.2, 0.7), ("два", 0.8, 1.3), ("три", 2.2, 2.7)]);
        let out = detach_overlap_words(vec![source], &runs);
        assert_eq!(out.len(), 2);
        assert_eq!(
            (out[0].text.as_str(), out[0].speaker.as_str()),
            ("раз два", "A")
        );
        assert_eq!(
            (out[1].text.as_str(), out[1].speaker.as_str()),
            ("три", "B")
        );
        assert!((out[1].start - 2.2).abs() < 1e-9 && (out[1].end - 2.7).abs() < 1e-9);
    }

    #[test]
    fn detach_requires_foreign_share_at_least_sixty_percent() {
        let runs = vec![voice_run(0.0, 0.4, "A"), voice_run(0.4, 1.0, "B")];
        let mut source = utt(0.0, 1.0, "A", "хвост");
        source.words = words(&[("хвост", 0.0, 1.0)]);
        let out = detach_overlap_words(vec![source.clone()], &runs);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].speaker, "B");

        let near = vec![voice_run(0.0, 0.4, "A"), voice_run(0.401, 1.0, "B")];
        let out = detach_overlap_words(vec![source], &near);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].speaker, "A");
    }

    #[test]
    fn detach_overlap_words_preserves_non_detaching_cases() {
        let cases = [
            (
                "inside_own_run",
                vec![voice_run(0.0, 2.0, "A"), voice_run(2.5, 4.0, "B")],
                2.0,
                words(&[("раз", 0.2, 0.7), ("два", 1.2, 1.9)]),
            ),
            (
                "half_covered_by_own_run",
                vec![voice_run(0.0, 2.0, "A"), voice_run(2.0, 4.0, "B")],
                2.4,
                words(&[("раз", 0.2, 0.7), ("хвост", 1.6, 2.4)]),
            ),
            (
                "own_cover_beats_other_cover_below_half",
                vec![voice_run(0.0, 1.27, "A"), voice_run(1.34, 2.4, "B")],
                2.0,
                words(&[("раз", 0.2, 0.7), ("хвост", 1.0, 1.6)]),
            ),
            (
                "no_nearby_other_voice",
                vec![voice_run(0.0, 2.0, "A"), voice_run(4.0, 6.0, "B")],
                3.0,
                words(&[("раз", 0.2, 0.7), ("три", 2.2, 2.7)]),
            ),
            (
                "ended_other_voice_run",
                vec![voice_run(0.0, 2.3, "A"), voice_run(2.4, 2.6, "B")],
                2.7,
                words(&[("раз", 0.2, 0.7), ("три", 2.2, 2.7)]),
            ),
            (
                "inside_other_clean_run",
                vec![voice_run(0.0, 2.0, "A"), voice_run(2.0, 4.0, "B")],
                3.6,
                words(&[("раз", 0.2, 0.7), ("чужая", 2.1, 2.6), ("фраза", 2.7, 3.2)]),
            ),
            (
                "single_voice_run",
                vec![voice_run(0.0, 2.0, "A")],
                3.0,
                words(&[("раз", 0.2, 0.7), ("три", 2.2, 2.7)]),
            ),
        ];
        for (name, runs, end, list) in cases {
            let text = list
                .iter()
                .map(|w| w.w.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let mut source = utt(0.0, end, "A", &text);
            source.words = list;
            let out = detach_overlap_words(vec![source], &runs);
            assert_eq!(out.len(), 1, "{name}: {out:?}");
            assert_eq!(
                (out[0].speaker.as_str(), out[0].text.as_str()),
                ("A", text.as_str()),
                "{name}"
            );
            assert_eq!((out[0].start, out[0].end), (0.0, end), "{name}");
        }
    }

    #[test]
    fn segmentation_runs_detach_second_voice_word() {
        let mut classes = vec![1u8; 296];
        classes.extend(vec![4u8; 30]);
        classes.extend(vec![2u8; 293]);
        let segmentation = seg(classes);
        let diar_units = vec![utt(0.0, 5.0, "A", "a"), utt(5.0, 10.0, "B", "b")];
        let embs = vec![Some(vec![1.0, 0.0]), Some(vec![0.0, 1.0])];
        let mut labels: std::collections::HashMap<usize, usize> =
            [(0, 0), (1, 0)].into_iter().collect();
        let outcome = super::super::speaker_assignment::apply(
            &segmentation,
            &diar_units,
            &embs,
            &[5.0, 5.0],
            &[1.0, 1.0],
            &mut labels,
            &std::collections::HashSet::new(),
            &std::collections::HashSet::new(),
            2,
        );
        let names: std::collections::HashMap<usize, &str> =
            [(labels[&0], "A"), (labels[&1], "B")].into_iter().collect();
        let runs: Vec<Utterance> = outcome
            .voice_runs
            .iter()
            .filter_map(|run| {
                names
                    .get(&run.label)
                    .map(|name| voice_run(run.start, run.end, name))
            })
            .collect();
        assert_eq!(runs.len(), 2);
        let mut source = utt(0.0, 5.7, "A", "раз два три");
        source.words = words(&[("раз", 0.3, 0.8), ("два", 0.9, 1.4), ("три", 4.9, 5.7)]);
        let out = detach_overlap_words(vec![source], &runs);
        assert_eq!(out.len(), 2);
        assert_eq!(
            (out[0].text.as_str(), out[0].speaker.as_str()),
            ("раз два", "A")
        );
        assert_eq!(
            (out[1].text.as_str(), out[1].speaker.as_str()),
            ("три", "B")
        );
        assert!((out[1].start - 4.9).abs() < 1e-9 && (out[1].end - 5.7).abs() < 1e-9);
    }

    #[test]
    fn outer_bounds_extend_within_cap_and_stop_at_foreign_speaker() {
        let tree = DiarIntervalTree::new(&[utt(0.9, 5.0, "A", "a")]);
        let mut single = utt(0.0, 6.2, "unknown", "раз два");
        single.words = words(&[("раз", 1.1, 1.8), ("два", 2.0, 5.0)]);
        let out = split_utterance_by_word_speakers(&single, &tree);
        assert_eq!(out.len(), 1);
        assert!((out[0].start - 0.6).abs() < 1e-6 && (out[0].end - 5.5).abs() < 1e-6);

        let guard_tree = DiarIntervalTree::new(&[
            utt(0.0, 0.85, "B", "b0"),
            utt(0.9, 5.0, "A", "a"),
            utt(5.15, 6.0, "B", "b1"),
        ]);
        let guarded = split_utterance_by_word_speakers(&single, &guard_tree);
        assert_eq!(guarded.len(), 1);
        assert!((guarded[0].start - 0.85).abs() < 1e-6 && (guarded[0].end - 5.15).abs() < 1e-6);
    }
}
