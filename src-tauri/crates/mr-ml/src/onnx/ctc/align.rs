use std::collections::HashMap;

use super::greedy::FrameSpan;
use super::{AlignedWord, CtcHypothesis, CtcWord};
use crate::hotwords::{normalize_term, normalize_word, parse_hotwords};

fn align_map(a: &[String], b: &[String]) -> Vec<Option<usize>> {
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in dp.iter_mut().enumerate().skip(1) {
        row[0] = i;
    }
    for (j, v) in dp[0].iter_mut().enumerate().skip(1) {
        *v = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let sub = dp[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]);
            dp[i][j] = sub.min(dp[i - 1][j] + 1).min(dp[i][j - 1] + 1);
        }
    }
    let mut map: Vec<Option<usize>> = vec![None; n];
    let (mut i, mut j) = (n, m);
    while i > 0 && j > 0 {
        if dp[i][j] == dp[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]) {
            map[i - 1] = Some(j - 1);
            i -= 1;
            j -= 1;
        } else if dp[i][j] == dp[i - 1][j] + 1 {
            i -= 1;
        } else {
            j -= 1;
        }
    }
    map
}

pub(super) fn align_conf_timed(
    target: &[String],
    source: &[CtcWord],
    spans: &[FrameSpan],
) -> (Vec<f64>, Vec<FrameSpan>) {
    let a: Vec<String> = target.iter().map(|w| normalize_word(w)).collect();
    let b: Vec<String> = source.iter().map(|w| normalize_word(&w.text)).collect();
    align_map(&a, &b)
        .into_iter()
        .map(|o| {
            o.map(|k| (source[k].confidence, spans.get(k).copied().unwrap_or(None)))
                .unwrap_or((0.0, None))
        })
        .unzip()
}

// Без гейта близости бонус CTC затирал бы несвязанные слова («проект» → «объектом»).
fn edit_dist(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, &ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, &cb) in b.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(ca != cb))
                .min(prev[j + 1] + 1)
                .min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

fn split_edge_punct(word: &str) -> (&str, &str, &str) {
    let Some((begin, _)) = word.char_indices().find(|(_, ch)| ch.is_alphanumeric()) else {
        return ("", word, "");
    };
    let Some((last, ch)) = word
        .char_indices()
        .rev()
        .find(|(_, ch)| ch.is_alphanumeric())
    else {
        return ("", word, "");
    };
    let end = last + ch.len_utf8();
    (&word[..begin], &word[begin..end], &word[end..])
}

fn dedup_edge_punct<'a>(
    lead: &'a str,
    rep_first: &str,
    rep_last: &str,
    trail: &'a str,
) -> (&'a str, &'a str) {
    let rep_lead = split_edge_punct(rep_first).0;
    let rep_trail = split_edge_punct(rep_last).2;
    let lead = if !rep_lead.is_empty() && lead.ends_with(rep_lead) {
        &lead[..lead.len() - rep_lead.len()]
    } else {
        lead
    };
    let trail = if !rep_trail.is_empty() && trail.starts_with(rep_trail) {
        &trail[rep_trail.len()..]
    } else {
        trail
    };
    (lead, trail)
}

pub(super) fn preserve_punct(orig: &str, replacement: &str) -> String {
    let (lead, _, trail) = split_edge_punct(orig);
    let (lead, trail) = dedup_edge_punct(lead, replacement, replacement, trail);
    if lead.is_empty() && trail.is_empty() {
        return replacement.to_string();
    }
    let mut out = String::with_capacity(lead.len() + replacement.len() + trail.len());
    out.push_str(lead);
    out.push_str(replacement);
    out.push_str(trail);
    out
}

fn has_inner_punct(slice: &[AlignedWord]) -> bool {
    if slice.len() < 2 {
        return false;
    }
    slice[..slice.len() - 1]
        .iter()
        .any(|w| !split_edge_punct(&w.text).2.is_empty())
        || slice[1..]
            .iter()
            .any(|w| !split_edge_punct(&w.text).0.is_empty())
}
pub fn align_to_reference(
    rnnt_text: &str,
    ctc: &CtcHypothesis,
    hotwords: &[String],
    threshold: f64,
) -> Vec<AlignedWord> {
    align_to_reference_timed(rnnt_text, ctc, &[], hotwords, threshold)
}

pub fn align_to_reference_timed(
    rnnt_text: &str,
    ctc: &CtcHypothesis,
    times: &[Option<(f64, f64)>],
    hotwords: &[String],
    threshold: f64,
) -> Vec<AlignedWord> {
    let entries = parse_hotwords(hotwords);
    // Ключи короче 2 символов (предлоги «к», «о», «c») вызывали бы ложные замены коротких слов.
    let mut full: HashMap<String, &str> = entries
        .iter()
        .map(|e| (normalize_word(&e.boost), e.to_display.as_str()))
        .filter(|(key, _)| key.chars().count() >= 2)
        .collect();
    for entry in &entries {
        if entry.to_display.contains(' ') {
            for word in entry.to_display.split_whitespace() {
                let key = normalize_word(word);
                if key.chars().count() >= 2 {
                    full.entry(key).or_insert(word);
                }
            }
        }
    }
    let in_dict = |w: &str| -> bool {
        let n = normalize_word(w);
        full.contains_key(&n)
            || normalize_term(w)
                .split(' ')
                .any(|p| full.contains_key(&normalize_word(p)))
    };
    let rwords: Vec<String> = rnnt_text.split_whitespace().map(str::to_string).collect();
    let a: Vec<String> = rwords.iter().map(|w| normalize_word(w)).collect();
    let b: Vec<String> = ctc.words.iter().map(|w| normalize_word(&w.text)).collect();
    let src_of = align_map(&a, &b);
    let out: Vec<AlignedWord> = rwords
        .into_iter()
        .enumerate()
        .map(|(i, w)| {
            let mut text = w.clone();
            let mut confidence = 0.0;
            let (mut start_sec, mut end_sec) = (0.0, 0.0);
            if let Some(Some(j)) = src_of.get(i).copied() {
                if let Some(cw) = ctc.words.get(j) {
                    confidence = cw.confidence;
                    if let Some((a, b)) = times.get(j).copied().flatten() {
                        start_sec = a;
                        end_sec = b;
                    }
                    let nw = normalize_word(&w);
                    let nc = normalize_word(&cw.text);
                    // SAFETY: бонусное слово — только при близком написании и уверенности ≥ порога;
                    // `longest >= 2` открывает замену 1 символа в двухбуквенных аббревиатурах.
                    let close = {
                        let longest = nw.chars().count().max(nc.chars().count());
                        !nc.is_empty()
                            && longest >= 2
                            && edit_dist(&nw, &nc) <= (longest / 3).max(1)
                    };
                    if nc != nw && confidence >= threshold && close && in_dict(&cw.text) {
                        let replacement = full.get(&nc).copied().unwrap_or(cw.text.as_str());
                        text = preserve_punct(&w, replacement);
                    }
                }
            }
            let needs_review = confidence < threshold;
            AlignedWord {
                text,
                confidence,
                needs_review,
                start_sec,
                end_sec,
            }
        })
        .collect();
    let mut pairs: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    for e in &entries {
        if let Some(from) = &e.from {
            let from_chars: usize = from.iter().map(|w| w.chars().count()).sum();
            let to: Vec<String> = e
                .to_display
                .split_whitespace()
                .map(str::to_string)
                .collect();
            if from_chars >= 2 && !to.is_empty() {
                pairs.push((from.clone(), to));
            }
        }
    }
    pairs.sort_by_key(|x| std::cmp::Reverse(x.0.len()));
    if pairs.is_empty() {
        return out;
    }
    let mut protected: Vec<(usize, usize)> = Vec::new();
    let norm_words: Vec<String> = out.iter().map(|w| normalize_word(&w.text)).collect();
    for entry in &entries {
        let term: Vec<String> = entry
            .to_display
            .split_whitespace()
            .map(normalize_word)
            .filter(|word| !word.is_empty())
            .collect();
        if term.is_empty() || term.len() > out.len() {
            continue;
        }
        for start in 0..=out.len() - term.len() {
            if norm_words[start..start + term.len()] == term[..] {
                protected.push((start, start + term.len()));
            }
        }
    }
    let mut res = Vec::with_capacity(out.len());
    let mut i = 0;
    while i < out.len() {
        let mut hit: Option<(&Vec<String>, usize)> = None;
        for (from, to) in &pairs {
            if out.len() - i >= from.len()
                && norm_words[i..i + from.len()] == from[..]
                && !crate::dictionary::has_protected_conflict(&protected, i, i + from.len())
                && !has_inner_punct(&out[i..i + from.len()])
            {
                hit = Some((to, from.len()));
                break;
            }
        }
        if let Some((to, n)) = hit {
            let conf = out[i..i + n].iter().map(|w| w.confidence).sum::<f64>() / n as f64;
            let start_sec = out[i..i + n]
                .iter()
                .filter(|w| w.end_sec > 0.0)
                .map(|w| w.start_sec)
                .fold(f64::INFINITY, f64::min);
            let end_sec = out[i..i + n]
                .iter()
                .map(|w| w.end_sec)
                .fold(0.0f64, f64::max);
            let (start_sec, end_sec) = if start_sec.is_finite() && end_sec > 0.0 {
                (start_sec, end_sec)
            } else {
                (0.0, 0.0)
            };
            let last_to = to.len() - 1;
            let (lead, trail) = dedup_edge_punct(
                split_edge_punct(&out[i].text).0,
                &to[0],
                &to[last_to],
                split_edge_punct(&out[i + n - 1].text).2,
            );
            res.extend(to.iter().enumerate().map(|(k, t)| {
                let mut text = String::new();
                if k == 0 {
                    text.push_str(lead);
                }
                text.push_str(t);
                if k == last_to {
                    text.push_str(trail);
                }
                AlignedWord {
                    text,
                    confidence: conf,
                    needs_review: false,
                    start_sec,
                    end_sec,
                }
            }));
            i += n;
        } else {
            res.push(out[i].clone());
            i += 1;
        }
    }
    res
}
