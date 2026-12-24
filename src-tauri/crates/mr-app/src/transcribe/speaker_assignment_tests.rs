use super::*;

use super::resolve::should_keep_self_cluster;
use crate::transcribe::test_support;

fn aggregate_spans_reference(spans: &[SpeakerSpan]) -> Vec<SpeakerSpan> {
    let frame_sec = FRAME_SAMPLES as f64 / 16000.0;
    let frames = spans
        .iter()
        .map(|s| (s.end / frame_sec).ceil() as usize)
        .max()
        .unwrap_or(0);
    if frames == 0 {
        return vec![];
    }
    let mut votes: Vec<HashMap<usize, f32>> = vec![HashMap::new(); frames];
    for span in spans {
        let start = ((span.start / frame_sec).floor() as usize).min(frames);
        let end = ((span.end / frame_sec).ceil() as usize).min(frames);
        for frame in &mut votes[start..end] {
            *frame.entry(span.label).or_default() += 1.0;
        }
    }
    let best: Vec<Option<usize>> = votes
        .iter()
        .map(|frame| {
            frame
                .iter()
                .max_by(|a, b| a.1.total_cmp(b.1).then_with(|| b.0.cmp(a.0)))
                .map(|(&label, _)| label)
        })
        .collect();
    let min_frames = ((1.0 / frame_sec).round() as usize).max(1);
    let mut out = Vec::new();
    let mut i = 0;
    while i < best.len() {
        let Some(label) = best[i] else {
            i += 1;
            continue;
        };
        let start = i;
        i += 1;
        while i < best.len() && best[i] == Some(label) {
            i += 1;
        }
        if i - start >= min_frames {
            out.push(SpeakerSpan {
                start: start as f64 * frame_sec,
                end: i as f64 * frame_sec,
                label,
            });
        }
    }
    out
}

#[test]
fn aggregate_spans_matches_frame_voting_reference() {
    let span = |start: f64, end: f64, label: usize| SpeakerSpan { start, end, label };
    let cases: Vec<Vec<SpeakerSpan>> = vec![
        vec![],
        vec![span(0.0, 1.2, 1)],
        vec![span(0.0, 1.2, 5)],
        vec![span(0.0, 1.0, 1), span(0.5, 1.5, 2)],
        vec![span(0.0, 1.0, 2), span(0.5, 1.5, 1)],
        vec![span(0.0, 1.0, 1), span(1.0, 1.4, 2), span(1.4, 3.0, 1)],
        vec![span(0.0, 1.0, 1), span(2.0, 3.2, 1)],
        vec![span(0.0, 1.0, 1), span(0.8, 2.0, 2), span(1.5, 3.0, 3)],
        vec![span(0.0, 2.0, 1), span(0.0, 2.0, 2), span(1.0, 2.0, 2)],
        vec![span(0.3, 0.3, 1), span(0.0, 1.0, 2)],
    ];
    for spans in cases {
        assert_eq!(
            aggregate_spans(&spans),
            aggregate_spans_reference(&spans),
            "spans={spans:?}"
        );
    }
    let mut state = 123456789u64;
    let mut rng = move || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) as f64 / u64::from(u32::MAX) as f64
    };
    for _ in 0..50 {
        let spans: Vec<SpeakerSpan> = (0..40)
            .map(|_| {
                let start = (rng() * 8.0 * 50.0).floor() / 50.0;
                let len = (rng() * 3.0 * 50.0).ceil() / 50.0;
                span(start, start + len, 1 + (rng() * 3.0) as usize)
            })
            .collect();
        assert_eq!(
            aggregate_spans(&spans),
            aggregate_spans_reference(&spans),
            "spans={spans:?}"
        );
    }
}

#[test]
fn aggregate_spans_keeps_absolute_time_of_late_spans() {
    let span = SpeakerSpan {
        start: 100.0,
        end: 103.0,
        label: 0,
    };
    let out = aggregate_spans(&[span]);
    assert_eq!(out.len(), 1, "{out:?}");
    assert!((out[0].start - 100.0).abs() < 0.05, "{out:?}");
    assert!((out[0].end - 103.0).abs() < 0.05, "{out:?}");
}

fn utterance(start: f64, end: f64) -> Utterance {
    let mut u = test_support::utt(start, end, "", None, "");
    u.diarized = false;
    u.silhouette = 0.0;
    u
}

fn cos_vec(c: f64) -> Vec<f64> {
    vec![c, (1.0 - c * c).sqrt()]
}

fn run_apply(
    segmentation: &Segmentation,
    utterances: &[Utterance],
    embs: &[Option<Vec<f64>>],
    durs: &[f64],
    labels: &mut HashMap<usize, usize>,
) -> Outcome {
    run_apply_with(segmentation, utterances, embs, durs, labels, (&[], &[], 0))
}

fn run_apply_with(
    segmentation: &Segmentation,
    utterances: &[Utterance],
    embs: &[Option<Vec<f64>>],
    durs: &[f64],
    labels: &mut HashMap<usize, usize>,
    (protected, separated, max_speakers): (&[usize], &[(usize, usize)], usize),
) -> Outcome {
    let quals = vec![1.0; utterances.len()];
    let protected: HashSet<usize> = protected.iter().copied().collect();
    let separated: HashSet<(usize, usize)> = separated.iter().copied().collect();
    apply(
        segmentation,
        utterances,
        embs,
        durs,
        &quals,
        labels,
        &protected,
        &separated,
        max_speakers,
    )
}

#[test]
fn overlap_frame_goes_to_incoming_speaker() {
    let mut classes = vec![1u8; 10];
    classes.extend(vec![4u8; 5]);
    classes.extend(vec![2u8; 10]);
    let locals = local_frames(&classes);
    assert_eq!((locals[12], locals[2]), (Some(1), Some(0)));
}

#[test]
fn simultaneous_local_speakers_respect_max_speakers() {
    let mut classes = vec![1; 296];
    classes.extend(vec![2; 293]);
    let segmentation = test_support::seg(classes);
    let utterances = vec![utterance(0.0, 5.0), utterance(5.0, 10.0)];
    let embs = vec![Some(vec![1.0, 0.0]), Some(vec![0.0, 1.0])];

    let mut labels_2 = [(0, 0), (1, 0)].into_iter().collect();
    let outcome = run_apply_with(
        &segmentation,
        &utterances,
        &embs,
        &[5.0, 5.0],
        &mut labels_2,
        (&[], &[], 2),
    );
    assert_ne!(labels_2[&0], labels_2[&1]);
    assert!(outcome.spans.iter().any(|s| s.label == labels_2[&0]));
    assert!(outcome.spans.iter().any(|s| s.label == labels_2[&1]));

    let mut labels_1 = [(0, 0), (1, 0)].into_iter().collect();
    run_apply_with(
        &segmentation,
        &utterances,
        &embs,
        &[5.0, 5.0],
        &mut labels_1,
        (&[], &[], 1),
    );
    assert_eq!(labels_1[&0], labels_1[&1]);
}

#[test]
fn voice_runs_exclude_overlap_frames() {
    let mut classes = vec![1u8; 296];
    classes.extend(vec![4u8; 30]);
    classes.extend(vec![2u8; 293]);
    let segmentation = test_support::seg(classes);
    let utterances = vec![utterance(0.0, 5.0), utterance(5.0, 10.0)];
    let embs = vec![Some(vec![1.0, 0.0]), Some(vec![0.0, 1.0])];
    let mut labels = [(0, 0), (1, 0)].into_iter().collect();
    let outcome = run_apply_with(
        &segmentation,
        &utterances,
        &embs,
        &[5.0, 5.0],
        &mut labels,
        (&[], &[], 2),
    );
    let frame = FRAME_SAMPLES as f64 / 16000.0;
    let first = outcome
        .voice_runs
        .iter()
        .find(|r| r.label == labels[&0])
        .unwrap();
    assert!(first.end <= 296.0 * frame + 1e-6);
    let second = outcome
        .voice_runs
        .iter()
        .find(|r| r.label == labels[&1])
        .unwrap();
    assert!(second.start >= 325.0 * frame - 1e-9);
    let mid_overlap = 311.0 * frame;
    assert!(outcome
        .voice_runs
        .iter()
        .all(|r| r.end <= mid_overlap || r.start > mid_overlap));
    let incoming = outcome
        .spans
        .iter()
        .find(|s| s.label == labels[&1])
        .unwrap();
    assert!(incoming.start <= 296.0 * frame + 1e-6);
}

#[test]
fn resolve_label_conflicts_handles_candidates_new_labels_short_overlap_and_limit() {
    let votes_two = HashMap::from([
        (0, HashMap::from([(10, 6.0), (11, 1.0)])),
        (1, HashMap::from([(10, 6.0), (11, 5.0)])),
    ]);
    let mut next = 12;
    let (l, _) = resolve_label_conflicts(
        &votes_two,
        &HashMap::from([((0, 1), 2.0)]),
        &[0.0, 4.0],
        0,
        &HashMap::new(),
        &mut next,
    );
    assert_eq!((l[&0], l[&1]), (10, 11));

    let votes_one = HashMap::from([
        (0, HashMap::from([(10, 6.0)])),
        (1, HashMap::from([(10, 6.0)])),
    ]);
    let mut next_new = 20;
    let (l_new, _) = resolve_label_conflicts(
        &votes_one,
        &HashMap::from([((0, 1), 1.0)]),
        &[0.0, 4.0],
        0,
        &HashMap::new(),
        &mut next_new,
    );
    assert_eq!((l_new[&0], l_new[&1], next_new), (10, 20, 21));

    let mut next_short = 20;
    let (l_short, _) = resolve_label_conflicts(
        &votes_one,
        &HashMap::from([((0, 1), 0.4)]),
        &[0.0, 4.0],
        0,
        &HashMap::new(),
        &mut next_short,
    );
    assert_eq!((l_short[&0], l_short[&1]), (10, 10));

    let votes_three = HashMap::from([
        (0, HashMap::from([(10, 6.0)])),
        (1, HashMap::from([(10, 6.0)])),
        (2, HashMap::from([(10, 6.0)])),
    ]);
    let mut next_cap = 11;
    let (l_cap, _) = resolve_label_conflicts(
        &votes_three,
        &HashMap::from([((0, 1), 1.0), ((0, 2), 1.0)]),
        &[0.0, 4.0, 8.0],
        2,
        &HashMap::new(),
        &mut next_cap,
    );
    assert_eq!(l_cap.values().copied().collect::<HashSet<_>>().len(), 2);

    let globals = HashMap::from([(10, vec![1.0, 0.0]), (11, vec![0.0, 1.0])]);
    let mut next_unvoted = 12;
    let (l_unvoted, _) = resolve_label_conflicts(
        &votes_one,
        &HashMap::from([((0, 1), 1.0)]),
        &[0.0, 4.0],
        2,
        &globals,
        &mut next_unvoted,
    );
    assert_eq!((l_unvoted[&0], l_unvoted[&1], next_unvoted), (10, 10, 12));
}

#[test]
fn promoted_voice_follows_window_vote_only_with_embedding_support() {
    let segmentation = test_support::seg(vec![1; 300]);
    let utterances = vec![
        utterance(0.0, 1.0),
        utterance(1.0, 2.0),
        utterance(2.0, 3.0),
    ];
    for (promoted_emb, expected) in [(vec![0.0, 1.0], 1usize), (vec![0.8, 0.2], 0)] {
        let embs = vec![
            Some(vec![1.0, 0.0]),
            Some(vec![1.0, 0.0]),
            Some(promoted_emb),
        ];
        let mut labels = HashMap::from([(0usize, 0usize), (1, 0), (2, 1)]);
        run_apply_with(
            &segmentation,
            &utterances,
            &embs,
            &[1.0, 1.0, 1.0],
            &mut labels,
            (&[2], &[], 0),
        );
        assert_eq!(labels[&2], expected);
    }
}

#[test]
fn window_vote_keeps_clean_utterance_with_strong_self_cluster() {
    let segmentation = test_support::seg(vec![1; 350]);
    let utterances = vec![
        utterance(0.0, 2.5),
        utterance(2.5, 5.0),
        utterance(5.0, 7.0),
        utterance(12.0, 14.5),
    ];
    let embs = vec![
        Some(vec![1.0, 0.0, 0.0]),
        Some(vec![1.0, 0.0, 0.0]),
        Some(vec![0.1, 0.995, 0.0]),
        Some(vec![0.0, 1.0, 0.0]),
    ];
    let mut labels = HashMap::from([(0usize, 0usize), (1, 0), (2, 1), (3, 1)]);
    run_apply(
        &segmentation,
        &utterances,
        &embs,
        &[2.5, 2.5, 2.0, 2.5],
        &mut labels,
    );
    assert_eq!(labels[&2], 1);
}

#[test]
fn window_vote_updates_short_weak_and_conflicting_utterances() {
    let segmentation = test_support::seg(vec![1; 550]);
    let utterances = vec![
        utterance(0.0, 2.5),
        utterance(2.5, 5.0),
        utterance(5.0, 6.2),
        utterance(6.2, 8.2),
        utterance(8.2, 10.2),
        utterance(15.0, 23.0),
    ];
    let embs = vec![
        Some(vec![1.0, 0.0, 0.0]),
        Some(vec![1.0, 0.0, 0.0]),
        Some(vec![0.0, 1.0, 0.0]),
        Some(vec![0.1, 0.2, 0.975]),
        Some(vec![0.73, 0.68, 0.0]),
        Some(vec![0.0, 1.0, 0.0]),
    ];
    let mut labels = HashMap::from([(0usize, 0usize), (1, 0), (2, 1), (3, 1), (4, 1), (5, 1)]);
    run_apply(
        &segmentation,
        &utterances,
        &embs,
        &[2.5, 2.5, 1.2, 2.0, 2.0, 8.0],
        &mut labels,
    );
    assert_eq!((labels[&2], labels[&3], labels[&4]), (0, 0, 0));

    let mut w0 = vec![1u8; 296];
    w0.extend(vec![2u8; 293]);
    let conflict_seg = test_support::seg_windows(vec![(0, w0), (16000 * 6, vec![1u8; 590])]);
    let conflict_utts = vec![
        utterance(0.0, 5.0),
        utterance(4.0, 11.0),
        utterance(20.0, 25.0),
    ];
    let conflict_embs = vec![
        Some(vec![1.0, 0.0]),
        Some(vec![0.9, 0.436]),
        Some(vec![0.4, 0.916]),
    ];
    let mut conflict_labels = HashMap::from([(0usize, 0usize), (1, 0), (2, 1)]);
    run_apply(
        &conflict_seg,
        &conflict_utts,
        &conflict_embs,
        &[5.0, 7.0, 5.0],
        &mut conflict_labels,
    );
    assert_ne!(conflict_labels[&0], conflict_labels[&1]);
}

#[test]
fn self_cluster_retention_does_not_rejoin_cooccurring_conflict_neighbor() {
    let mut w0 = vec![1u8; 255];
    w0.extend(vec![2u8; 335]);
    let segmentation = test_support::seg_windows(vec![(0, w0), (16000 * 4, vec![1u8; 590])]);
    let utterances = vec![
        utterance(2.5, 5.0),
        utterance(4.0, 7.0),
        utterance(25.0, 33.0),
        utterance(0.0, 4.0),
        utterance(10.0, 14.0),
        utterance(35.0, 43.0),
    ];
    let embs = vec![
        Some(vec![0.2, 0.98]),
        Some(vec![0.8, 0.6]),
        Some(vec![0.0, 1.0]),
        Some(vec![1.0, 0.0]),
        Some(vec![1.0, 0.0]),
        Some(vec![1.0, 0.0]),
    ];
    let mut labels = HashMap::from([(0usize, 1usize), (1, 0), (2, 1), (3, 0), (4, 0), (5, 0)]);
    run_apply(
        &segmentation,
        &utterances,
        &embs,
        &[2.5, 3.0, 8.0, 8.0, 7.0, 8.0],
        &mut labels,
    );
    assert_eq!((labels[&1], labels[&0]), (1, 0));
}

#[test]
fn non_overlapping_monologue_split_stays_with_overall_voice() {
    let mut w0 = vec![1u8; 296];
    w0.extend(vec![2u8; 178]);
    let segmentation = test_support::seg(w0);
    let utterances = vec![
        utterance(0.0, 5.0),
        utterance(5.0, 8.0),
        utterance(20.0, 28.0),
    ];
    let embs = vec![
        Some(vec![1.0, 0.0]),
        Some(vec![1.0, 0.0]),
        Some(vec![0.0, 1.0]),
    ];
    let mut labels = HashMap::from([(0usize, 0usize), (1, 0), (2, 1)]);
    run_apply(
        &segmentation,
        &utterances,
        &embs,
        &[5.0, 3.0, 8.0],
        &mut labels,
    );
    assert_eq!((labels[&0], labels[&1], labels[&2]), (0, 0, 1));
}

#[test]
fn short_unassigned_local_does_not_spawn_new_global_speaker() {
    let mut w0 = vec![1u8; 296];
    w0.extend(vec![2u8; 36]);
    let segmentation = test_support::seg(w0);
    let utterances = vec![utterance(0.0, 5.0), utterance(5.0, 5.6)];
    let embs = vec![Some(vec![1.0, 0.0]), Some(vec![0.0, 1.0])];
    let mut labels = HashMap::from([(0usize, 0usize)]);
    let outcome = run_apply(&segmentation, &utterances, &embs, &[5.0, 0.6], &mut labels);
    assert_eq!(labels[&0], 0);
    assert_eq!(labels.get(&1), None);
    assert!(outcome.voice_runs.iter().all(|span| span.label == 0));
}

#[test]
fn single_speaker_monologue_split_merges_only_above_strict_threshold() {
    let mut w0 = vec![1u8; 296];
    w0.extend(vec![2u8; 178]);
    let segmentation = test_support::seg(w0);
    let utterances = vec![utterance(0.0, 5.0), utterance(5.0, 8.0)];

    let mut merged_labels = HashMap::from([(0usize, 0usize)]);
    let outcome = run_apply(
        &segmentation,
        &utterances,
        &[Some(vec![1.0, 0.0]), Some(vec![0.99, 0.14])],
        &[5.0, 3.0],
        &mut merged_labels,
    );
    assert_eq!((merged_labels[&0], merged_labels[&1]), (0, 0));
    assert!(outcome.voice_runs.iter().all(|span| span.label == 0));

    // Сходство 0.75 ниже строгого монопорога 0.85: отдельный диктор в паузе не поглощается.
    let mut split_labels = HashMap::from([(0usize, 0usize)]);
    run_apply(
        &segmentation,
        &utterances,
        &[Some(vec![1.0, 0.0]), Some(vec![0.75, 0.6614])],
        &[5.0, 3.0],
        &mut split_labels,
    );
    assert_eq!((split_labels[&0], split_labels[&1]), (0, 1));
}

#[test]
fn self_cluster_retention_ignores_singleton_or_same_voice_target() {
    let embs = vec![
        Some(vec![1.0, 0.0]),
        Some(vec![0.8, 0.6]),
        Some(vec![1.0, 0.0]),
    ];
    let label_of = HashMap::from([(0usize, 0usize), (1, 1), (2, 0)]);
    assert!(!should_keep_self_cluster(
        1,
        1,
        &embs,
        &[2.0, 1.6, 2.0],
        &label_of,
        Some(&[1.0, 0.0]),
        false
    ));

    let pair_embs = vec![
        Some(vec![1.0, 0.0]),
        Some(vec![0.8, 0.6]),
        Some(vec![0.8, 0.6]),
    ];
    let pair_labels = HashMap::from([(0usize, 0usize), (1, 1), (2, 1)]);
    assert!(!should_keep_self_cluster(
        1,
        1,
        &pair_embs,
        &[8.0, 1.6, 1.6],
        &pair_labels,
        Some(&[1.0, 0.0]),
        false
    ));
}

#[test]
fn separated_close_voices_resist_single_local_window_overwrite() {
    let segmentation = test_support::seg(vec![1u8; 1650]);
    let voice_a = vec![1.0, 0.0];
    let voice_b = cos_vec(0.84);
    let utterances = vec![
        utterance(0.0, 8.0),
        utterance(8.1, 16.1),
        utterance(16.2, 18.2),
        utterance(18.4, 19.5),
        utterance(19.7, 21.7),
        utterance(21.9, 23.9),
        utterance(24.1, 26.6),
    ];
    let embs = vec![
        Some(voice_a.clone()),
        Some(voice_a.clone()),
        Some(voice_a),
        Some(voice_b.clone()),
        Some(cos_vec(0.94)),
        Some(voice_b.clone()),
        Some(voice_b),
    ];
    let mut labels = HashMap::from([
        (0usize, 0usize),
        (1, 0),
        (2, 1),
        (3, 1),
        (4, 1),
        (5, 1),
        (6, 1),
    ]);
    run_apply_with(
        &segmentation,
        &utterances,
        &embs,
        &[8.0, 8.0, 2.0, 1.1, 2.0, 2.0, 2.5],
        &mut labels,
        (&[], &[(0, 1)], 0),
    );
    assert_eq!(
        (0..=6).map(|i| labels[&i]).collect::<Vec<_>>(),
        vec![0, 0, 0, 0, 0, 1, 1]
    );
}

#[test]
fn separated_close_voices_follow_multi_speaker_window_assignment() {
    let mut classes = vec![1u8; 296];
    classes.extend(vec![2u8; 293]);
    let segmentation = test_support::seg(classes);
    let utterances = vec![
        utterance(0.0, 5.0),
        utterance(5.1, 7.5),
        utterance(7.6, 10.0),
    ];
    let embs = vec![
        Some(vec![1.0, 0.0]),
        Some(cos_vec(0.98)),
        Some(cos_vec(0.84)),
    ];
    let mut labels = HashMap::from([(0usize, 0usize), (1, 0), (2, 1)]);
    run_apply_with(
        &segmentation,
        &utterances,
        &embs,
        &[5.0, 2.4, 2.4],
        &mut labels,
        (&[], &[(0, 1)], 0),
    );
    assert_eq!((labels[&0], labels[&1], labels[&2]), (0, 1, 1));
}

#[test]
fn monologue_collapse_keeps_separated_protection_with_non_canonical_pair() {
    let frames = |sec: f64| ((sec * 16000.0) / FRAME_SAMPLES as f64).round() as usize;
    let first = frames(4.05);
    let total = frames(14.0);
    let mut classes = vec![1u8; first];
    classes.extend(vec![2u8; total - first]);
    let segmentation = test_support::seg(classes);
    let voice_a = vec![1.0, 0.0, 0.0];
    let voice_b = vec![0.56, 0.0, (1.0f64 - 0.56 * 0.56).sqrt()];
    let voice_b_anchor = vec![-0.20, 0.0, (1.0f64 - 0.20 * 0.20).sqrt()];
    let utterances = vec![
        utterance(0.0, 4.0),
        utterance(4.1, 12.1),
        utterance(12.2, 13.8),
        utterance(20.0, 28.0),
    ];
    let embs = vec![
        Some(voice_a.clone()),
        Some(voice_a),
        Some(voice_b),
        Some(voice_b_anchor),
    ];
    let durs = [4.0, 8.0, 1.6, 8.0];

    let mut protected_labels = HashMap::from([(0usize, 0usize), (1, 0), (2, 1), (3, 1)]);
    run_apply_with(
        &segmentation,
        &utterances,
        &embs,
        &durs,
        &mut protected_labels,
        (&[], &[(1, 0)], 0),
    );
    assert_eq!((protected_labels[&2], protected_labels[&3]), (1, 1));

    // При пустом множестве разделённых пар сходство 0.56 >= 0.55 позволяет слияние с voice_a.
    let mut unprotected_labels = HashMap::from([(0usize, 0usize), (1, 0), (2, 1), (3, 1)]);
    run_apply(
        &segmentation,
        &utterances,
        &embs,
        &durs,
        &mut unprotected_labels,
    );
    assert_eq!(unprotected_labels[&2], 0);
}
