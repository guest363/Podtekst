use std::collections::HashMap;

use super::align::align_conf_timed;
use super::greedy::{decode_ctc_greedy_rows, log_add, render_words, to_log_row, FrameSpan};
use super::tokenize::is_char_vocab;
use super::trie::{build_word_boundaries, contains_seq, HotwordTrie, TrieState};
use super::{CtcHypothesis, CtcWord};

const TOP_K: usize = 16;

pub fn decode_ctc_beam(
    logprobs: &[Vec<f32>],
    vocab: &[String],
    blank: usize,
    beam_width: usize,
    hotword_ids: &[Vec<i64>],
    bonus: f32,
) -> CtcHypothesis {
    decode_ctc_beam_timed(logprobs, vocab, blank, beam_width, hotword_ids, bonus).0
}

pub fn decode_ctc_beam_timed(
    logprobs: &[Vec<f32>],
    vocab: &[String],
    blank: usize,
    beam_width: usize,
    hotword_ids: &[Vec<i64>],
    bonus: f32,
) -> (CtcHypothesis, Vec<FrameSpan>) {
    let boundaries = build_word_boundaries(vocab);
    let char_mode = is_char_vocab(vocab);
    let trie = (!hotword_ids.is_empty() && bonus > 0.0).then(|| HotwordTrie::build(hotword_ids));
    let rows: Vec<Vec<f32>> = logprobs.iter().map(|row| to_log_row(row)).collect();
    decode_ctc_beam_with_trie(
        &rows,
        vocab,
        blank,
        beam_width,
        hotword_ids,
        bonus,
        &boundaries,
        char_mode,
        trie.as_ref(),
    )
}

fn add_beam_prob(
    next: &mut HashMap<Vec<i64>, (f32, f32, TrieState)>,
    prefix: &[i64],
    delta_pb: f32,
    delta_pnb: f32,
    make_state: impl FnOnce() -> TrieState,
) {
    // get_mut избегает клонирования prefix и вычисления state на уже существующих путях.
    if let Some(e) = next.get_mut(prefix) {
        if delta_pb != f32::NEG_INFINITY {
            e.0 = log_add(e.0, delta_pb);
        }
        if delta_pnb != f32::NEG_INFINITY {
            e.1 = log_add(e.1, delta_pnb);
        }
    } else {
        next.insert(prefix.to_vec(), (delta_pb, delta_pnb, make_state()));
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn decode_ctc_beam_with_trie(
    log_rows: &[Vec<f32>],
    vocab: &[String],
    blank: usize,
    beam_width: usize,
    hotword_ids: &[Vec<i64>],
    bonus: f32,
    boundaries: &[bool],
    char_mode: bool,
    trie: Option<&HotwordTrie>,
) -> (CtcHypothesis, Vec<FrameSpan>) {
    let bw = beam_width.max(1);
    let mut beams: Vec<(Vec<i64>, f32, f32, TrieState)> = vec![(
        Vec::new(),
        0.0,
        f32::NEG_INFINITY,
        TrieState::new(if trie.is_some() { hotword_ids.len() } else { 0 }),
    )];
    let mut order: Vec<usize> = Vec::new();
    let mut next: HashMap<Vec<i64>, (f32, f32, TrieState)> = HashMap::new();
    let mut cand: Vec<i64> = Vec::new();
    let mut scored: Vec<(f32, Vec<i64>, f32, f32, TrieState)> = Vec::new();
    for lp in log_rows {
        order.clear();
        order.extend(0..lp.len());
        if order.len() > TOP_K {
            order.select_nth_unstable_by(TOP_K, |&a, &b| lp[b].total_cmp(&lp[a]));
            order.truncate(TOP_K);
        }
        if !order.contains(&blank) {
            order.push(blank);
        }
        for (prefix, pb, pnb, state) in &beams {
            let total = log_add(*pb, *pnb);
            add_beam_prob(
                &mut next,
                prefix,
                total + lp[blank],
                f32::NEG_INFINITY,
                || state.clone(),
            );
            let last = prefix.last().copied();
            for &c in &order {
                if c == blank {
                    continue;
                }
                let pnb_add = if Some(c as i64) == last {
                    add_beam_prob(&mut next, prefix, f32::NEG_INFINITY, *pnb + lp[c], || {
                        state.clone()
                    });
                    *pb + lp[c]
                } else {
                    total + lp[c]
                };
                cand.clear();
                cand.extend_from_slice(prefix);
                cand.push(c as i64);
                add_beam_prob(&mut next, &cand, f32::NEG_INFINITY, pnb_add, || {
                    let mut next_state = state.clone();
                    if let Some(trie) = trie {
                        next_state.advance(trie, prefix, c as i64, boundaries, char_mode);
                    }
                    next_state
                });
            }
        }
        // ЗАЧЕМ: при узком beam многотокеновые термины выбиваются до конца слова,
        // поэтому учитываем префиксный trie в ранжировании pruning без искажения pb/pnb.
        scored.clear();
        if let Some(trie) = trie {
            scored.extend(next.drain().map(|(p, (a, b, state))| {
                let score = log_add(a, b) + state.bonus(trie, p.len(), bonus);
                (score, p, a, b, state)
            }));
        } else {
            scored.extend(
                next.drain()
                    .map(|(p, (a, b, state))| (log_add(a, b), p, a, b, state)),
            );
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.truncate(bw);
        beams.clear();
        beams.extend(scored.drain(..).map(|(_, p, a, b, state)| (p, a, b, state)));
    }
    let mut best_prefix: Vec<i64> = Vec::new();
    let mut best_score = f32::NEG_INFINITY;
    for (prefix, pb, pnb, _) in &beams {
        let mut s = log_add(*pb, *pnb);
        for hw in hotword_ids {
            if contains_seq(prefix, hw, boundaries, char_mode) {
                s += bonus;
            }
        }
        if s > best_score {
            best_score = s;
            best_prefix = prefix.clone();
        }
    }
    let (greedy, greedy_spans) = decode_ctc_greedy_rows(log_rows, vocab, blank);
    let beam_texts: Vec<String> = {
        let w = render_words(&best_prefix, &vec![1.0; best_prefix.len()], vocab, blank);
        w.into_iter().map(|x| x.text).collect()
    };
    let (confs, spans) = align_conf_timed(&beam_texts, &greedy.words, &greedy_spans);
    let words: Vec<CtcWord> = beam_texts
        .into_iter()
        .zip(confs)
        .map(|(text, confidence)| CtcWord { text, confidence })
        .collect();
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
