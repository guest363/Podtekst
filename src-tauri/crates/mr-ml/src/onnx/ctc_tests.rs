use super::align::preserve_punct;
use super::greedy::to_log_row;
use super::model::parse_bonus;
use super::tokenize::{build_hotword_ids, parse_vocab_line, tokenize_term};
use super::trie::{
    build_word_boundaries, contains_seq, is_word_boundary_fast, HotwordTrie, TrieState,
};
use super::*;
use crate::hotwords::DEFAULT_CONFIDENCE_THRESHOLD;

fn vocab4() -> Vec<String> {
    ["<unk>", "▁", "▁а", "▁б", "<blk>"]
        .into_iter()
        .map(str::to_string)
        .collect()
}

fn char_vocab() -> Vec<String> {
    [
        " ", ".", "А", "И", "С", "а", "б", "г", "и", "л", "м", "н", "о", "т", "у", "<blk>",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

fn ctc_hyp(words: &[(&str, f64)]) -> CtcHypothesis {
    CtcHypothesis {
        text: words.iter().map(|(w, _)| *w).collect::<Vec<_>>().join(" "),
        words: words
            .iter()
            .map(|&(w, confidence)| CtcWord {
                text: w.to_string(),
                confidence,
            })
            .collect(),
    }
}

fn aligned_texts(rnnt_text: &str, ctc: &CtcHypothesis, hotwords: &[&str]) -> Vec<String> {
    let hw: Vec<String> = hotwords.iter().map(|s| (*s).to_string()).collect();
    align_to_reference(rnnt_text, ctc, &hw, DEFAULT_CONFIDENCE_THRESHOLD)
        .into_iter()
        .map(|w| w.text)
        .collect()
}

#[test]
fn bonus_override_accepts_only_bounded_values() {
    for (raw, expected) in [
        ("2.5", Some(2.5)),
        (" 0 ", Some(0.0)),
        ("10", Some(10.0)),
        ("10.1", None),
        ("-1", None),
        ("нет", None),
    ] {
        assert_eq!(parse_bonus(raw), expected, "raw={raw}");
    }
}

#[test]
fn greedy_collapses_repeats_blank_and_tracks_spans() {
    let v = vocab4();
    let frames = vec![
        vec![0.0, 0.0, 5.0, 0.0, 0.0],
        vec![0.0, 0.0, 5.0, 0.0, 0.0],
        vec![0.0, 0.0, 0.0, 0.0, 5.0],
        vec![0.0, 0.0, 0.0, 5.0, 0.0],
    ];
    let (h, spans) = decode_ctc_greedy_timed(&frames, &v, 4);
    assert_eq!(h.text, "а б");
    assert_eq!(spans, vec![Some((0, 1)), Some((3, 3))]);
    assert!(h.words.iter().all(|w| (0.0..=1.0).contains(&w.confidence)));
}

#[test]
fn to_log_row_normalizes_probs_logprobs_and_negative_logits() {
    let v = vocab4();
    // Вход — softmax-вероятности, а не лог-вероятности: без ln уверенность
    // вышла бы exp(0.9) ≈ 2.46 и выпала бы из диапазона [0, 1].
    let prob_frames = vec![
        vec![0.02, 0.03, 0.9, 0.03, 0.02],
        vec![0.02, 0.03, 0.03, 0.02, 0.9],
    ];
    let h = decode_ctc_greedy(&prob_frames, &v, 4);
    assert_eq!(h.text, "а");
    assert!((h.words[0].confidence - 0.9).abs() < 1e-5);

    let log_row = [
        0.1f32.ln(),
        0.2f32.ln(),
        0.6f32.ln(),
        0.05f32.ln(),
        0.05f32.ln(),
    ];
    for (actual, expected) in to_log_row(&log_row).into_iter().zip(log_row) {
        assert!((actual - expected).abs() < 1e-6);
    }

    // Все логиты < 0 — это ещё не лог-вероятности: сумма exp должна быть 1.
    let out = to_log_row(&[-3.0, -1.0, -2.0]);
    let sum: f32 = out.iter().map(|x| x.exp()).sum();
    assert!((sum - 1.0).abs() < 1e-6, "сумма {sum}");
    assert!(out[1] > out[2] && out[2] > out[0]);
}

#[test]
fn contains_seq_respects_subword_and_char_boundaries() {
    let sub_v: Vec<String> = ["<unk>", "▁", "▁ит", "о", "г", "<blk>"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let sub_wb = build_word_boundaries(&sub_v);
    assert!(contains_seq(&[2], &[2], &sub_wb, false));
    assert!(contains_seq(&[2, 0, 3], &[2], &sub_wb, false));
    assert!(!contains_seq(&[2, 3, 4], &[2], &sub_wb, false));
    assert!(!contains_seq(&[1, 2, 3, 4], &[1, 2, 3], &sub_wb, false));

    let char_v = char_vocab();
    let hw = tokenize_term("ит", &char_v);
    assert!(hw.contains(&vec![8, 13]) && hw.contains(&vec![3, 13]));
    let char_wb = build_word_boundaries(&char_v);
    assert!(contains_seq(&[8, 13, 0, 5], &[8, 13], &char_wb, true));
    assert!(contains_seq(&[5, 0, 8, 13], &[8, 13], &char_wb, true));
    assert!(contains_seq(&[5, 0, 8, 13, 1], &[8, 13], &char_wb, true));
    assert!(!contains_seq(&[8, 13, 12, 7], &[8, 13], &char_wb, true));
    assert!(!contains_seq(
        &[10, 5, 7, 11, 8, 13],
        &[8, 13],
        &char_wb,
        true
    ));
}

#[test]
fn align_corrects_flags_and_propagates_spans() {
    let ctc = ctc_hyp(&[("сбер", 0.9), ("банк", 0.2)]);
    let times = [Some((0.5, 0.8)), Some((0.9, 1.2))];
    let aligned = align_to_reference_timed(
        "сбир банк",
        &ctc,
        &times,
        &["Сбер".to_string()],
        DEFAULT_CONFIDENCE_THRESHOLD,
    );
    assert_eq!(aligned.len(), 2);
    assert_eq!(aligned[0].text, "Сбер");
    assert!(!aligned[0].needs_review);
    assert!(aligned[1].needs_review);
    assert_eq!((aligned[0].start_sec, aligned[0].end_sec), (0.5, 0.8));
    assert_eq!((aligned[1].start_sec, aligned[1].end_sec), (0.9, 1.2));
}

#[test]
fn beam_bonus_prefers_hotword() {
    let v = vocab4();
    // Кадр 0: «а» и «б» почти равны — без бонуса побеждает «а».
    let frames = vec![vec![0.0, 0.0, 3.0, 2.9, 0.0], vec![0.0, 0.0, 0.0, 0.0, 5.0]];
    assert_eq!(decode_ctc_beam(&frames, &v, 4, 4, &[], 0.0).text, "а");
    let hw = tokenize_term("б", &v);
    assert!(!hw.is_empty());
    assert_eq!(decode_ctc_beam(&frames, &v, 4, 4, &hw, 5.0).text, "б");
}

#[test]
fn tokenize_term_prefers_pieces_keeps_chars_and_skips_missing() {
    // Вокаб без ▁-куска на старте слова: даёт разделитель + буквы; без букв — пусто.
    let chars_only: Vec<String> = ["<unk>", "▁", "м", "е", "<blk>"]
        .into_iter()
        .map(str::to_string)
        .collect();
    assert_eq!(tokenize_term("ме", &chars_only), vec![vec![1, 2, 3]]);
    assert!(tokenize_term("ме", &["<unk>".to_string(), "▁".to_string()]).is_empty());

    let with_pieces: Vec<String> = ["<unk>", "▁", "▁на", "н", "а", "д", "о", "до", "<blk>"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let vars = tokenize_term("надо", &with_pieces);
    assert!(vars.contains(&vec![2, 7]));
    assert!(vars.contains(&vec![1, 3, 4, 5, 6]));
}

#[test]
fn align_rejects_unrelated_dict_word_and_low_confidence() {
    let unrelated = ctc_hyp(&[("объект", 0.9)]);
    assert_eq!(
        aligned_texts("проект готов", &unrelated, &["объект"])[0],
        "проект"
    );

    let weak = align_to_reference(
        "сбир",
        &ctc_hyp(&[("сбер", 0.2)]),
        &["Сбер".to_string()],
        DEFAULT_CONFIDENCE_THRESHOLD,
    );
    assert_eq!(weak[0].text, "сбир");
    assert!(weak[0].needs_review);
}

#[test]
fn align_applies_pairs_and_protects_canonical_terms() {
    let ctc = ctc_hyp(&[("секс", 0.4), ("баг", 0.3)]);
    let paired = align_to_reference(
        "секс-баг вылез",
        &ctc,
        &["секс-баг => фикс багов".to_string()],
        DEFAULT_CONFIDENCE_THRESHOLD,
    );
    assert_eq!(paired.len(), 3);
    assert_eq!(
        (paired[0].text.as_str(), paired[1].text.as_str()),
        ("фикс", "багов")
    );
    assert!(!paired[0].needs_review && !paired[1].needs_review);

    let empty = ctc_hyp(&[]);
    assert_eq!(
        aligned_texts(
            "опен код хаб",
            &empty,
            &["опен код => OpenCode", "опен код хаб"],
        ),
        vec!["опен", "код", "хаб"]
    );
    assert_eq!(
        aligned_texts(
            "я мерши, юзер, флоу и юзер флоу!",
            &empty,
            &["я => I", "мерши => merge", "юзер флоу => User Flow",],
        ),
        vec!["я", "merge,", "юзер,", "флоу", "и", "User", "Flow!"]
    );
    assert_eq!(
        aligned_texts(
            "мерж и мердж реквест",
            &empty,
            &["мерж => мердж", "мердж реквест => Merge Request"],
        ),
        vec!["мердж", "и", "Merge", "Request"]
    );
}

#[test]
fn align_preserves_punct_and_allows_two_char_abbr() {
    assert_eq!(
        aligned_texts("«сбир,»", &ctc_hyp(&[("сбер", 0.9)]), &["Сбер"]),
        vec!["«Сбер,»"]
    );
    assert_eq!(preserve_punct("С++.", "C++"), "C++.");
    assert_eq!(preserve_punct(".net,", ".NET"), ".NET,");
    assert_eq!(preserve_punct("«Сбир»", "«Сбер»"), "«Сбер»");
    assert_eq!(
        aligned_texts("в том числе.", &ctc_hyp(&[]), &["в том числе => т.ч."]),
        vec!["т.ч."]
    );

    let ctc = ctc_hyp(&[("ск", 0.9), ("рф", 0.9)]);
    assert_eq!(aligned_texts("ук рф", &ctc, &["СК РФ"]), vec!["СК", "рф"]);
    assert_eq!(aligned_texts("на рф", &ctc, &["СК РФ"]), vec!["на", "рф"]);
    assert_eq!(
        aligned_texts(
            "он дома",
            &ctc_hyp(&[("о", 0.9), ("дома", 0.9)]),
            &["подписка о невыезде"],
        ),
        vec!["он", "дома"]
    );
    assert_eq!(
        aligned_texts(
            "CI тест",
            &ctc_hyp(&[("c", 0.9), ("тест", 0.9)]),
            &["си шарп => C#"],
        ),
        vec!["CI", "тест"]
    );
}

#[test]
fn beam_trie_keeps_multitoken_hotword_alive_before_completion() {
    let v: Vec<String> = ["<unk>", "▁", "▁у", "г", "л", "▁л", "<blk>"]
        .into_iter()
        .map(str::to_string)
        .collect();
    // На кадре 0 дистрактор `▁л` (3.6) сильнее `▁у` (3.0): при beam_width=1 без trie
    // префикс `▁у` отбрасывается сразу и до окончания `гл` не доживает.
    let frames = vec![
        vec![0.0, 0.0, 3.0, 0.0, 0.0, 3.6, 0.0],
        vec![0.0, 0.0, 0.0, 5.0, 0.0, 0.0, 4.9],
        vec![0.0, 0.0, 0.0, 0.0, 5.0, 0.0, 4.9],
    ];
    assert_eq!(decode_ctc_beam(&frames, &v, 6, 1, &[], 0.0).text, "лгл");
    let hw = tokenize_term("угл", &v);
    assert!(hw.contains(&vec![2, 3, 4]));
    assert_eq!(decode_ctc_beam(&frames, &v, 6, 1, &hw, 3.0).text, "угл");
}

#[test]
fn beam_trie_does_not_force_prefix_of_longer_word() {
    let v: Vec<String> = ["<unk>", "▁", "▁ит", "о", "г", "<blk>"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let frames = vec![
        vec![0.0, 0.0, 5.0, 0.0, 0.0, 0.0],
        vec![0.0, 0.0, 0.0, 5.0, 0.0, 0.0],
        vec![0.0, 0.0, 0.0, 0.0, 5.0, 0.0],
    ];
    let hw = tokenize_term("ит", &v);
    assert_eq!(decode_ctc_beam(&frames, &v, 5, 4, &hw, 3.0).text, "итог");
}

#[test]
fn incremental_trie_state_matches_full_prefix_scan() {
    // Эталон — прежний расчёт: полный обход префикса от каждого начала с
    // множеством засчитанных терминов на вызов (в бою epoch был свой на кандидата).
    fn reference_score(
        trie: &HotwordTrie,
        prefix: &[i64],
        boundaries: &[bool],
        char_mode: bool,
        bonus: f32,
    ) -> f32 {
        let hotwords = trie
            .nodes
            .iter()
            .filter_map(|node| node.terminal_id)
            .max()
            .map_or(0, |max| max + 1);
        let mut seen = vec![false; hotwords];
        let mut completed = 0usize;
        let mut best_lookahead = 0.0f32;
        for start in 0..prefix.len() {
            if char_mode && start > 0 && !is_word_boundary_fast(prefix[start - 1], boundaries) {
                continue;
            }
            let mut cur = 0usize;
            let mut step = 0usize;
            for &token in &prefix[start..] {
                let Ok(pos) = trie.nodes[cur]
                    .children
                    .binary_search_by_key(&token, |(key, _)| *key)
                else {
                    break;
                };
                cur = trie.nodes[cur].children[pos].1;
                step += 1;
                let end_pos = start + step;
                if let Some(tid) = trie.nodes[cur].terminal_id {
                    if end_pos < prefix.len() {
                        if is_word_boundary_fast(prefix[end_pos], boundaries) && !seen[tid] {
                            seen[tid] = true;
                            completed += 1;
                        }
                    } else if !seen[tid] {
                        best_lookahead = best_lookahead.max(bonus);
                    }
                } else if end_pos == prefix.len() {
                    let frac = step as f32 / trie.nodes[cur].min_end_depth.max(1) as f32;
                    best_lookahead = best_lookahead.max(bonus * frac);
                }
            }
        }
        completed as f32 * bonus + best_lookahead
    }

    let hotwords = vec![
        vec![2, 3],
        vec![2, 3, 4],
        vec![3, 4, 5],
        vec![6],
        vec![2, 3],
    ];
    let trie = HotwordTrie::build(&hotwords);
    let boundaries: Vec<bool> = [true, true, false, false, false, true, true, true]
        .into_iter()
        .collect();
    let tokens = [2i64, 3, 4, 5, 2, 3, 6, 3, 4, 5, 2, 2, 3, 4];
    for char_mode in [false, true] {
        for bonus in [1.5f32, 3.0] {
            let mut state = TrieState::new(hotwords.len());
            let mut prefix = Vec::new();
            let check = |state: &TrieState, prefix: &[i64]| {
                let expected = reference_score(&trie, prefix, &boundaries, char_mode, bonus);
                let actual = state.bonus(&trie, prefix.len(), bonus);
                assert!(
                    (actual - expected).abs() < 1e-6,
                    "char_mode={char_mode} bonus={bonus} prefix={prefix:?}: {actual} != {expected}"
                );
            };
            check(&state, &prefix);
            for &token in &tokens {
                state.advance(&trie, &prefix, token, &boundaries, char_mode);
                prefix.push(token);
                check(&state, &prefix);
            }
        }
    }
}

#[test]
fn parse_vocab_line_preserves_space_token_zero() {
    for (line, expected) in [
        ("  0", Some((0, " ".to_string()))),
        ("  0\r", Some((0, " ".to_string()))),
        ("а 110", Some((110, "а".to_string()))),
        ("<blk> 145", Some((145, "<blk>".to_string()))),
        ("▁ 1", Some((1, "▁".to_string()))),
        ("", None),
    ] {
        assert_eq!(parse_vocab_line(line), expected, "line={line:?}");
    }
}

#[test]
fn char_vocab_greedy_decodes_words_spans_and_confidence() {
    let v = char_vocab();
    let blank = v.len() - 1;
    let row = |idx: usize| -> Vec<f32> {
        let mut r = vec![0.0; v.len()];
        r[idx] = 6.0;
        r
    };
    let frames = vec![row(2), row(0), row(0), row(5), row(blank), row(5)];
    let (hyp, spans) = decode_ctc_greedy_timed(&frames, &v, blank);
    assert_eq!(hyp.text, "А аа");
    assert_eq!(spans, vec![Some((0, 0)), Some((3, 5))]);
    assert!(hyp.words.iter().all(|w| w.confidence > 0.9));
    let (_, repeated_spans) = decode_ctc_greedy_timed(&[row(5), row(5)], &v, blank);
    assert_eq!(repeated_spans, vec![Some((0, 1))]);
}

#[test]
fn char_vocab_beam_bonus_prefers_hotword_with_casing() {
    let v = char_vocab();
    let blank = v.len() - 1;
    let frame = |a: (usize, f32), b: (usize, f32)| -> Vec<f32> {
        let mut r = vec![0.0; v.len()];
        r[a.0] = a.1;
        r[b.0] = b.1;
        r
    };
    let frames = vec![frame((2, 3.6), (3, 3.0)), frame((13, 5.0), (blank, 0.0))];
    assert_eq!(decode_ctc_beam(&frames, &v, blank, 4, &[], 0.0).text, "Ат");
    let hw = tokenize_term("Ит", &v);
    assert_eq!(decode_ctc_beam(&frames, &v, blank, 4, &hw, 3.0).text, "Ит");
}

#[test]
fn beam_search_handles_prefix_collisions_repeats_and_determinism() {
    let v: Vec<String> = ["<unk>", "▁", "▁а", "б", "▁в", "<blk>"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let blank = 5;
    let frames = vec![
        vec![-5.0, -5.0, -0.3, -4.0, -0.4, -2.5],
        vec![-5.0, -5.0, -0.5, -4.0, -4.0, -0.6],
        vec![-5.0, -5.0, -4.0, -0.2, -4.0, -2.0],
        vec![-5.0, -5.0, -4.0, -0.3, -4.0, -1.8],
        vec![-5.0, -5.0, -4.0, -4.0, -0.2, -2.0],
    ];
    let hw = tokenize_term("аб в", &v);
    let first = decode_ctc_beam_timed(&frames, &v, blank, 4, &hw, 2.0);
    assert_eq!(first.0.text, "аб в");
    for _ in 0..8 {
        let next = decode_ctc_beam_timed(&frames, &v, blank, 4, &hw, 2.0);
        assert_eq!(next.0.text, first.0.text);
        assert_eq!(next.1, first.1);
        for (a, b) in next.0.words.iter().zip(&first.0.words) {
            assert_eq!(a.text, b.text);
            assert_eq!(a.confidence.to_bits(), b.confidence.to_bits());
        }
    }

    let tied = vec![vec![-5.0, -5.0, -0.5, -4.0, -0.5, -3.0]];
    let tied_first = decode_ctc_beam(&tied, &v, blank, 1, &[], 0.0).text;
    for _ in 0..8 {
        assert_eq!(
            decode_ctc_beam(&tied, &v, blank, 1, &[], 0.0).text,
            tied_first
        );
    }
}

#[test]
fn blank_penalty_recovers_suppressed_tokens_without_inflating_confidence() {
    let v = vocab4();
    let blank = 4;
    // Нормированные лог-вероятности: blank=-0.25 (~0.78), ▁а=-1.60 (~0.20), ▁б=-1.70 (~0.18)
    let row_a = vec![-5.0, -5.0, -1.60, -5.0, -0.25];
    let row_b = vec![-5.0, -5.0, -5.0, -1.70, -0.25];
    let frames = vec![row_a, row_b];

    let plain = decode_ctc_greedy_timed(&frames, &v, blank).0;
    assert!(plain.words.is_empty(), "{plain:?}");

    let rescued = decode_ctc_greedy_timed_penalized(&frames, &v, blank, 2.0).0;
    assert_eq!(rescued.text, "а б");
    assert_eq!(rescued.words.len(), 2);
    assert!(rescued.words[0].confidence < 0.25, "{:?}", rescued.words[0]);
    assert!(rescued.words[1].confidence < 0.25, "{:?}", rescued.words[1]);
}

#[test]
fn build_hotword_ids_dedupes_aliases_for_same_target() {
    let v: Vec<String> = [" ", "К", "А", "П", "к", "о", "а", "п", "<blk>"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let (single, _) = build_hotword_ids(&["КоАП".to_string()], &v);
    let (aliased, skipped) = build_hotword_ids(
        &["ко ап => КоАП".to_string(), "каап => КоАП".to_string()],
        &v,
    );
    assert_eq!(skipped, 0);
    assert_eq!(aliased, single);
}
