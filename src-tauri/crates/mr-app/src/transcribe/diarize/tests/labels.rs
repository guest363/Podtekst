use super::*;

#[test]
fn long_segments_cut_at_vad_minimum_in_second_half() {
    let mut probs = vec![0.9f32; 188];
    probs[31] = 0.0;
    probs[94] = 0.1;
    let out = group_segments(&[(0.0, 6.0)], &probs, 4.0, 0.5, 0);
    assert_eq!(out.len(), 2);
    assert!((out[0].1 - 94.0 * 0.032).abs() < 1e-5);
    assert_eq!(out[1].0, out[0].1);
    assert!(out.iter().all(|(s, e)| e - s <= 4.0));

    assert_eq!(
        group_segments(&[(0.0, 6.0)], &[], 4.0, 0.5, 0),
        vec![(0.0, 3.0), (3.0, 6.0)]
    );
}

#[test]
fn merge_quiet_short_loud_cap_and_subfloor() {
    let mut samples = vec![0.005f32; 16 * 16000];
    samples[6 * 16000..7 * 16000].fill(0.1);
    let groups = vec![
        (0.0, 1.0),
        (2.0, 3.0),
        (4.0, 5.0),
        (6.0, 7.0),
        (8.0, 9.0),
        (10.0, 13.0),
    ];
    assert_eq!(
        merge_quiet_short(&samples, groups, 0),
        vec![(0.0, 5.0), (6.0, 7.0), (8.0, 9.0), (10.0, 13.0)]
    );

    let quiet = vec![0.005f32; 16 * 16000];
    let eight: Vec<(f32, f32)> = (0..8)
        .map(|i| (i as f32 * 2.0, i as f32 * 2.0 + 1.0))
        .collect();
    let capped = merge_quiet_short(&quiet, eight, 0);
    assert_eq!(capped.len(), 2);
    assert!(capped[0].1 - capped[0].0 <= 12.0);

    let subfloor = vec![0.0005f32; 12 * 16000];
    let short_pair = vec![(0.0, 0.8), (2.0, 2.8)];
    assert_eq!(
        merge_quiet_short(&subfloor, short_pair.clone(), 1),
        short_pair
    );
    assert_eq!(
        merge_quiet_short(&subfloor, vec![(0.0, 4.0), (5.5, 6.2)], 1),
        vec![(0.0, 6.2)]
    );
}

#[test]
fn merge_quiet_short_with_evidence_cases() {
    let samples = vec![0.005f32; 6 * 16000];
    let system = vec![0.05f32; 6 * 16000];
    let pair = vec![(0.0, 1.0), (2.0, 3.0)];

    for (groups, spans, sys, expected) in [
        (
            pair.clone(),
            vec![
                (0.0, 1.0, FrameClass::LocalOnly),
                (1.0, 2.0, FrameClass::Uncertain),
                (2.0, 3.0, FrameClass::EchoOnly),
            ],
            None,
            vec![(0.0, 1.0), (2.0, 3.0)],
        ),
        (
            pair.clone(),
            vec![
                (0.0, 1.0, FrameClass::LocalOnly),
                (1.0, 2.0, FrameClass::Uncertain),
                (2.0, 3.0, FrameClass::DoubleTalk),
            ],
            None,
            vec![(0.0, 3.0)],
        ),
        (
            vec![(0.0, 1.0), (3.0, 4.0)],
            vec![
                (0.0, 1.0, FrameClass::LocalOnly),
                (1.0, 3.0, FrameClass::EchoOnly),
                (3.0, 4.0, FrameClass::LocalOnly),
            ],
            None,
            vec![(0.0, 1.0), (3.0, 4.0)],
        ),
        (
            pair,
            vec![
                (0.0, 1.0, FrameClass::LocalOnly),
                (1.0, 2.0, FrameClass::Uncertain),
                (2.0, 3.0, FrameClass::Uncertain),
            ],
            Some(system.as_slice()),
            vec![(0.0, 1.0), (2.0, 3.0)],
        ),
    ] {
        let ev = echo_evidence(6.0, &spans);
        assert_eq!(
            merge_quiet_short_with_evidence(&samples, groups, 0, Some(&ev), sys),
            expected
        );
    }
}

#[test]
fn fill_unit_labels_by_time_stays_within_utterance() {
    let same = vec![
        acoust_unit(0, 0.0, 1.0, vec![1.0, 0.0]),
        acoust_unit(0, 5.0, 6.0, vec![0.0, 1.0]),
    ];
    let mut same_labels = HashMap::from([(0usize, 7usize)]);
    fill_unit_labels_by_time(&same, &mut same_labels);
    assert_eq!(same_labels.get(&1), Some(&7));

    let cross = vec![
        acoust_unit(0, 0.0, 1.0, vec![1.0, 0.0]),
        acoust_unit(1, 5.0, 6.0, vec![0.0, 1.0]),
    ];
    let mut cross_labels = HashMap::from([(0usize, 7usize)]);
    fill_unit_labels_by_time(&cross, &mut cross_labels);
    assert!(!cross_labels.contains_key(&1));
}

#[test]
fn cannot_link_units_separates_voices_inside_one_utterance() {
    let frame_sec = mr_ml::onnx::segmentation::FRAME_SAMPLES as f64 / 16000.0;
    let mut classes = vec![1u8; 100];
    classes.extend(vec![2u8; 100]);
    let segmentation = seg(classes);
    let units = vec![
        acoust_unit(0, 0.0, 100.0 * frame_sec, vec![]),
        acoust_unit(0, 100.0 * frame_sec, 200.0 * frame_sec, vec![]),
    ];
    let core_pos = HashMap::from([(0usize, 0usize), (1, 1)]);
    assert_eq!(
        cannot_link_units(
            &units,
            &core_pos,
            SpeechSupport {
                segmentation: Some(&segmentation),
                vad_probs: None
            },
            &[]
        ),
        vec![(0, 1)]
    );
    assert!(cannot_link_units(&units, &core_pos, SpeechSupport::default(), &[]).is_empty());
}

#[test]
fn temporal_smoothing_removes_single_utterance_flip() {
    let utts: Vec<Utterance> = (0..5)
        .map(|i| utt(i as f64, i as f64 + 1.0, "Я", 0, "x"))
        .collect();
    let a = vec![1.0, 0.0];
    let embs = vec![
        Some(a.clone()),
        Some(a.clone()),
        Some(vec![0.9, 0.1]),
        Some(a.clone()),
        Some(a.clone()),
    ];
    let mut labels = HashMap::from([(0, 10), (1, 10), (2, 11), (3, 10), (4, 10)]);
    smooth_labels_mono(
        &utts,
        &embs,
        &[1.0; 5],
        &[1.0; 5],
        &mut labels,
        &std::collections::HashSet::new(),
    );
    assert!(labels.values().all(|&l| l == 10));

    let b = vec![0.0, 1.0];
    let embs_two = vec![
        Some(a.clone()),
        Some(a),
        Some(b.clone()),
        Some(b.clone()),
        Some(b),
    ];
    let mut labels_two = HashMap::from([(0, 0), (1, 0), (2, 1), (3, 1), (4, 1)]);
    smooth_labels_mono(
        &utts,
        &embs_two,
        &[1.0; 5],
        &[1.0; 5],
        &mut labels_two,
        &std::collections::HashSet::new(),
    );
    assert_eq!(labels_two[&0], labels_two[&1]);
    assert_eq!(labels_two[&2], labels_two[&4]);
    assert_ne!(labels_two[&0], labels_two[&2]);
}

#[test]
fn smoothing_restores_small_separated_cluster_on_long_recording() {
    let utts: Vec<Utterance> = (0..40)
        .map(|i| utt(i as f64, i as f64 + 0.5, "Я", 0, "x"))
        .collect();
    let a = vec![1.0, 0.0];
    let mut embs: Vec<Option<Vec<f64>>> = vec![Some(a); 40];
    embs[20] = Some(vec![0.9, 0.1]);
    let durs = vec![0.5; 40];
    let quals = vec![1.0; 40];
    let initial = || {
        let mut labels: HashMap<usize, usize> = (0..40).map(|i| (i, 0)).collect();
        labels.insert(20, 1);
        labels
    };
    let mut no_constraint = initial();
    smooth_labels_mono(
        &utts,
        &embs,
        &durs,
        &quals,
        &mut no_constraint,
        &std::collections::HashSet::new(),
    );
    assert_eq!(no_constraint[&20], 0);

    let mut separated = initial();
    smooth_labels_mono(
        &utts,
        &embs,
        &durs,
        &quals,
        &mut separated,
        &std::collections::HashSet::from([(0, 1)]),
    );
    assert_eq!(separated[&20], 1);
}

#[test]
fn merge_tiny_clusters_rules() {
    let vecs = vec![
        vec![1.0, 0.0],
        vec![1.0, 0.0],
        vec![0.0, 1.0],
        vec![0.0, 1.0],
        vec![0.7, 0.7],
    ];
    let weights = vec![10.0, 10.0, 10.0, 10.0, 1.0];
    let mut labels = vec![0usize, 0, 1, 1, 2];
    merge_tiny_clusters(&vecs, &mut labels, &weights, 1, &[], &[]);
    assert!(labels[4] == 0 || labels[4] == 1);

    let mut foreign = vecs.clone();
    foreign[4] = vec![-1.0, 0.0];
    let mut distinct = vec![0usize, 0, 1, 1, 2];
    merge_tiny_clusters(&foreign, &mut distinct, &weights, 1, &[], &[]);
    assert_eq!(distinct[4], 2);

    let mut prof_labels = vec![0usize, 0, 1, 1, 2];
    merge_tiny_clusters(
        &vecs,
        &mut prof_labels,
        &weights,
        1,
        &[profile("Известный Спикер", vec![0.7, 0.7])],
        &[],
    );
    assert_eq!(prof_labels[4], 2);

    let mut cl_labels = vec![0, 0, 1];
    merge_tiny_clusters(
        &[vec![1.0, 0.0], vec![1.0, 0.0], vec![0.9, 0.1]],
        &mut cl_labels,
        &[10.0, 10.0, 1.0],
        1,
        &[],
        &[(1, 2)],
    );
    assert_ne!(cl_labels[1], cl_labels[2]);

    let mut sep_labels = vec![0usize, 0, 0, 1, 1];
    merge_tiny_clusters(
        &[
            vec![1.0, 0.0],
            vec![1.0, 0.0],
            vec![1.0, 0.0],
            vec![0.0, 1.0],
            vec![0.0, 1.0],
        ],
        &mut sep_labels,
        &[40.0, 40.0, 40.0, 0.5, 0.5],
        1,
        &[],
        &[],
    );
    assert_eq!((sep_labels[3], sep_labels[4]), (1, 1));

    let mut cap_labels = vec![0usize, 0, 1];
    merge_tiny_clusters(
        &[vec![1.0, 0.0], vec![1.0, 0.0], vec![0.8, 0.6]],
        &mut cap_labels,
        &[800.0, 800.0, 20.0],
        1,
        &[],
        &[],
    );
    assert_eq!(cap_labels[2], 0);
}

#[test]
fn unlabelled_short_gets_nearest_time_label_without_panic() {
    let utts = vec![
        utt(0.0, 2.0, "A", 0, "a"),
        utt(10.0, 12.0, "B", 0, "b"),
        utt(9.0, 9.5, "A", 0, "short"),
    ];
    let mut labels = HashMap::from([(0, 7), (1, 8)]);
    fill_labels_by_time(&utts, &mut labels);
    assert_eq!(labels[&2], 8);
}
