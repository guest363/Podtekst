use super::*;

#[test]
fn promote_unmatched_utterances_rules() {
    let mut isolated_units = vec![
        acoust_unit(0, 0.0, 2.0, vec![1.0, 0.0]),
        acoust_unit(1, 10.0, 10.9, vec![0.0, 1.0]),
        acoust_unit(2, 20.0, 20.5, vec![0.0, 1.0]),
    ];
    let mut labels = HashMap::from([(0usize, 0usize)]);
    let mut next = 1usize;
    let promoted = promote_unmatched_utterances(
        &isolated_units,
        &mut labels,
        &mut next,
        0,
        SpeechSupport::default(),
        None,
    );
    assert_eq!(
        (promoted, labels.get(&1), labels.get(&2), next),
        (vec![1], Some(&1), None, 2)
    );

    let touching = vec![
        acoust_unit(0, 0.0, 2.0, vec![1.0, 0.0]),
        acoust_unit(1, 2.0, 3.0, vec![0.0, 1.0]),
    ];
    let mut touch_labels = HashMap::from([(0usize, 0usize)]);
    let mut touch_next = 1usize;
    assert!(promote_unmatched_utterances(
        &touching,
        &mut touch_labels,
        &mut touch_next,
        0,
        SpeechSupport::default(),
        None
    )
    .is_empty());
    assert!(!touch_labels.contains_key(&1));

    isolated_units[1].end = 11.0;
    isolated_units[1].dur = 1.0;
    isolated_units[2] = acoust_unit(2, 20.0, 21.0, vec![0.01, 1.0]);
    let mut shared_labels = HashMap::from([(0usize, 0usize)]);
    let mut shared_next = 1usize;
    let shared_promoted = promote_unmatched_utterances(
        &isolated_units,
        &mut shared_labels,
        &mut shared_next,
        0,
        SpeechSupport::default(),
        None,
    );
    assert_eq!(
        (
            shared_promoted,
            shared_labels.get(&1),
            shared_labels.get(&2)
        ),
        (vec![1], Some(&1), Some(&1))
    );

    let capped_units = vec![
        acoust_unit(0, 0.0, 2.0, vec![1.0, 0.0]),
        acoust_unit(1, 10.0, 11.0, vec![0.0, 1.0]),
    ];
    let mut cap_labels = HashMap::from([(0usize, 0usize)]);
    let mut cap_next = 1usize;
    assert!(promote_unmatched_utterances(
        &capped_units,
        &mut cap_labels,
        &mut cap_next,
        1,
        SpeechSupport::default(),
        None
    )
    .is_empty());
    assert!(!cap_labels.contains_key(&1));

    let dup_units = vec![
        acoust_unit(0, 0.0, 2.0, vec![1.0, 0.0]),
        acoust_unit(1, 10.0, 10.45, vec![0.0, 1.0]),
        acoust_unit(1, 10.0, 10.45, vec![0.0, 1.0]),
    ];
    let mut dup_labels = HashMap::from([(0usize, 0usize)]);
    let mut dup_next = 1usize;
    assert!(promote_unmatched_utterances(
        &dup_units,
        &mut dup_labels,
        &mut dup_next,
        0,
        SpeechSupport::default(),
        None
    )
    .is_empty());

    let join_units = vec![
        acoust_unit(0, 0.0, 2.0, vec![1.0, 0.0, 0.0]),
        acoust_unit(1, 3.0, 5.0, vec![0.0, 1.0, 0.0]),
        acoust_unit(2, 6.0, 7.2, vec![0.0, 0.35, (1.0f64 - 0.35 * 0.35).sqrt()]),
    ];
    let mut join_labels = HashMap::from([(0usize, 0usize), (1usize, 1usize)]);
    let mut join_next = 2usize;
    assert!(promote_unmatched_utterances(
        &join_units,
        &mut join_labels,
        &mut join_next,
        0,
        SpeechSupport::default(),
        None
    )
    .is_empty());
    assert_eq!((join_labels.get(&2), join_next), (Some(&1), 2));
}

#[test]
fn tiny_unmatched_noise_tail_is_not_promoted_on_long_recording() {
    let mut units = vec![
        acoust_unit(0, 0.0, 60.0, vec![1.0, 0.0]),
        acoust_unit(1, 70.0, 71.0, vec![0.0, 1.0]),
    ];
    let mut labels = HashMap::from([(0usize, 0usize)]);
    let mut next = 1usize;
    assert!(promote_unmatched_utterances(
        &units,
        &mut labels,
        &mut next,
        0,
        SpeechSupport::default(),
        None
    )
    .is_empty());
    assert!(!labels.contains_key(&1));

    units.push(acoust_unit(2, 80.0, 81.1, vec![0.0, 1.0]));
    let mut labels2 = HashMap::from([(0usize, 0usize)]);
    let mut next2 = 1usize;
    let promoted2 = promote_unmatched_utterances(
        &units,
        &mut labels2,
        &mut next2,
        0,
        SpeechSupport::default(),
        None,
    );
    assert_eq!(
        (promoted2, labels2.get(&1), labels2.get(&2)),
        (vec![1], Some(&1), Some(&1))
    );
}

#[test]
fn promoted_utterances_survive_coverage_renumbering_and_viterbi_smoothing() {
    let mut utterances = vec![
        utt(0.0, 8.0, "", 0, "one two three four"),
        utt(10.0, 12.0, "", 0, "five six"),
        utt(20.0, 22.0, "", 0, "seven eight"),
    ];
    let mut units = vec![
        acoust_unit(0, 0.0, 6.0, vec![1.0, 0.0]),
        acoust_unit(0, 6.0, 8.0, vec![0.0, 1.0]),
        acoust_unit(1, 10.0, 12.0, vec![0.0, -1.0]),
        acoust_unit(2, 20.0, 22.0, vec![0.0, -1.0]),
    ];
    let mut unit_labels = HashMap::from([(0usize, 0usize), (1, 1), (2, 3), (3, 3)]);
    super::coverage::split_covered_utterances(
        &mut utterances,
        &mut units,
        &mut unit_labels,
        SpeechSupport::default(),
    );
    assert_eq!(utterances.len(), 4);
    let promoted_units: Vec<usize> = units
        .iter()
        .enumerate()
        .filter(|(i, _)| unit_labels.get(i) == Some(&3))
        .map(|(_, u)| u.utterance)
        .collect();
    assert_eq!(promoted_units, vec![2, 3]);
    let label_of = HashMap::from([(0usize, 0usize), (1, 1), (2, 3), (3, 3)]);
    let promoted = promoted_utterances(&label_of, &HashSet::from([3usize]));
    assert_eq!(
        promoted,
        HashMap::from([(2usize, 3usize), (3usize, 3usize)])
    );

    let smooth_utts = vec![
        utt(0.0, 3.0, "Собеседник 1", 1, "альфа"),
        utt(3.1, 4.3, "Собеседник 2", 1, "бета"),
        utt(4.4, 8.0, "Собеседник 1", 1, "гамма"),
    ];
    let a = vec![1.0, 0.0];
    let embs = vec![Some(a.clone()), Some(cos_vec(0.75)), Some(a)];
    let mut smooth_labels = HashMap::from([(0usize, 0usize), (1, 1), (2, 0)]);
    let smooth_promoted = promoted_utterances(&smooth_labels, &HashSet::from([1usize]));
    smooth_labels_mono(
        &smooth_utts,
        &embs,
        &[3.0, 1.2, 3.6],
        &[1.0; 3],
        &mut smooth_labels,
        &std::collections::HashSet::new(),
    );
    assert_eq!(smooth_labels[&1], 0);
    restore_protected(&mut smooth_labels, &smooth_promoted);
    assert_eq!(smooth_labels[&1], 1);
}

#[test]
fn strong_echo_suppresses_promotion_unless_local_speech_is_present() {
    let units = vec![
        acoust_unit(0, 0.0, 2.0, vec![1.0, 0.0]),
        acoust_unit(1, 4.0, 5.5, vec![0.0, 1.0]),
        acoust_unit(2, 8.0, 9.5, vec![-1.0, 0.0]),
    ];
    let mut ev = echo_evidence(
        10.0,
        &[
            (0.0, 2.0, FrameClass::LocalOnly),
            (4.0, 5.2, FrameClass::Uncertain),
            (5.2, 5.5, FrameClass::LocalOnly),
            (8.0, 8.6, FrameClass::LocalOnly),
            (8.6, 9.5, FrameClass::EchoOnly),
        ],
    );
    ev.prominence = crate::transcribe::echo::STRONG_PROMINENCE + 10.0;

    let mut labels = HashMap::from([(0usize, 0usize)]);
    let mut next = 1usize;
    let promoted = promote_unmatched_utterances(
        &units,
        &mut labels,
        &mut next,
        0,
        SpeechSupport::default(),
        Some(&ev),
    );
    assert_eq!(
        (promoted, labels.get(&1), labels.get(&2)),
        (vec![1], None, Some(&1))
    );

    ev.prominence = 12.0;
    let mut weak_labels = HashMap::from([(0usize, 0usize)]);
    let mut weak_next = 1usize;
    assert_eq!(
        promote_unmatched_utterances(
            &units,
            &mut weak_labels,
            &mut weak_next,
            0,
            SpeechSupport::default(),
            Some(&ev)
        )
        .len(),
        2
    );
}

#[test]
fn short_unit_assignment_requires_margin() {
    assert!(!short_unit_matches(0.45, 0.43, 0.6));
    assert!(short_unit_matches(0.50, 0.449999, 0.6));
    assert!(!short_unit_matches(0.50, 0.450001, 0.6));
    assert!(short_unit_matches(0.45, 0.30, 0.6));
    assert!(!short_unit_matches(0.35, 0.10, 0.6));
    assert!(short_unit_matches(0.40, f64::NEG_INFINITY, 0.6));
    assert!(short_unit_matches(0.55, 0.54, 0.6));
    assert!(short_unit_matches(0.45, 0.44, 1.0));
}

#[test]
fn promote_short_fragment_requires_margin() {
    let ambiguous_units = vec![
        acoust_unit(0, 0.0, 2.0, cos_vec(0.45)),
        acoust_unit(1, 3.0, 5.0, cos_vec(0.43)),
        acoust_unit(2, 10.0, 10.9, vec![1.0, 0.0]),
    ];
    let mut labels = HashMap::from([(0usize, 0usize), (1usize, 1usize)]);
    let mut next = 2usize;
    assert!(promote_unmatched_utterances(
        &ambiguous_units,
        &mut labels,
        &mut next,
        0,
        SpeechSupport::default(),
        None
    )
    .is_empty());
    assert!(!labels.contains_key(&2));

    let clear_units = vec![
        acoust_unit(0, 0.0, 2.0, cos_vec(0.45)),
        acoust_unit(1, 3.0, 5.0, cos_vec(0.30)),
        acoust_unit(2, 10.0, 10.9, vec![1.0, 0.0]),
    ];
    let mut clear_labels = HashMap::from([(0usize, 0usize), (1usize, 1usize)]);
    let mut clear_next = 2usize;
    assert!(promote_unmatched_utterances(
        &clear_units,
        &mut clear_labels,
        &mut clear_next,
        0,
        SpeechSupport::default(),
        None
    )
    .is_empty());
    assert_eq!(clear_labels.get(&2), Some(&0));
}
