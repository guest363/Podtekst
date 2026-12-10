use super::*;
use crate::transcribe::test_support::{seg, utt as base_utt, words};
use mr_ml::onnx::segmentation::Segmentation;

fn utt(start: f64, end: f64, text: &str) -> Utterance {
    base_utt(start, end, "", Some(0), text)
}

fn reject_small_clusters(
    units: &[AcoustUnit],
    core: &[usize],
    labels: Vec<usize>,
    weights: &[f64],
    constraints: &[(usize, usize)],
    segmentation: Option<&Segmentation>,
) -> CoreClustering {
    super::reject_small_clusters(
        units,
        core,
        labels,
        weights,
        constraints,
        SpeechSupport {
            vad_probs: None,
            segmentation,
        },
        1..=8,
    )
}

fn unit(utterance: usize, start: f64, end: f64, label: usize) -> AcoustUnit {
    AcoustUnit {
        utterance,
        start,
        end,
        dur: end - start,
        quality: 1.0,
        embedding: if label == 0 {
            vec![1.0, 0.0]
        } else {
            vec![0.0, 1.0]
        },
    }
}

#[test]
fn rejects_far_outlier_without_merging_supported_speakers() {
    let mut units = vec![
        unit(0, 0.0, 10.0, 0),
        unit(1, 10.0, 20.0, 1),
        unit(2, 20.0, 21.0, 0),
    ];
    units[2].embedding = vec![-std::f64::consts::FRAC_1_SQRT_2; 2];
    let labels = reject_small_clusters(
        &units,
        &[0, 1, 2],
        vec![0, 1, 2],
        &[4.0, 4.0, 1.0],
        &[],
        None,
    );
    assert_ne!(labels.labels[0], labels.labels[1]);
    assert_eq!(
        labels
            .labels
            .iter()
            .copied()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        2
    );
}

#[test]
fn reject_small_clusters_enforces_share_duration_and_min_speakers() {
    for (major_end, minor_end, minor_weight, speakers, expected_core) in [
        (70.0, 72.1, 2.1, 1..=8, vec![0]),
        (60.0, 62.5, 2.5, 1..=8, vec![0, 1]),
        (8.0, 9.2, 1.2, 1..=8, vec![0]),
        (28.5, 30.5, 2.0, 1..=8, vec![0, 1]),
        (10.0, 11.0, 1.0, 2..=8, vec![0, 1]),
    ] {
        let units = vec![unit(0, 0.0, major_end, 0), unit(1, major_end, minor_end, 1)];
        let res = super::reject_small_clusters(
            &units,
            &[0, 1],
            vec![0, 1],
            &[4.0, minor_weight],
            &[],
            SpeechSupport::default(),
            speakers,
        );
        assert_eq!(res.core_units, expected_core, "{major_end}..{minor_end}");
    }
}

#[test]
fn splits_quarter_coverage_preserving_word_timestamps_and_text() {
    let mut u = utt(0.0, 8.0, "one two three four");
    u.words = words(&[
        ("one", 0.0, 1.0),
        ("two", 2.0, 3.0),
        ("three", 4.0, 5.0),
        ("four", 6.0, 7.0),
    ]);
    u.ctc_used = true;
    let original_words = u.words.clone();
    let mut utterances = vec![u];
    let mut units = vec![unit(0, 0.0, 6.0, 0), unit(0, 6.0, 8.0, 1)];
    let mut labels = HashMap::from([(0, 0), (1, 1)]);
    split_covered_utterances(
        &mut utterances,
        &mut units,
        &mut labels,
        SpeechSupport::default(),
    );
    assert_eq!(utterances.len(), 2);
    assert_eq!((utterances[0].end, utterances[1].start), (6.0, 6.0));
    assert_eq!(
        utterances
            .iter()
            .map(|u| u.text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        "one two three four"
    );
    let got_words: Vec<_> = utterances.iter().flat_map(|u| u.words.iter()).collect();
    for (got, want) in got_words.iter().zip(&original_words) {
        assert_eq!(
            (got.w.as_str(), got.start_sec, got.end_sec),
            (want.w.as_str(), want.start_sec, want.end_sec)
        );
    }
    assert_eq!(got_words.len(), original_words.len());
    assert_eq!(units[1].utterance, 1);
}

#[test]
fn overlapping_windows_with_different_labels_do_not_double_count() {
    let units = vec![
        unit(0, 0.0, 1.8, 0),
        unit(0, 0.9, 2.7, 0),
        unit(0, 1.8, 3.6, 1),
        unit(0, 2.7, 4.5, 1),
    ];
    let labels = HashMap::from([(0, 0), (1, 0), (2, 1), (3, 1)]);
    let durations = label_durations(&units, &labels, SpeechSupport::default());
    let total: f64 = durations.values().sum();
    assert!((total - 4.5).abs() < 1e-6, "{durations:?}");
    assert!(durations[&(0, 0)] > 0.0 && durations[&(0, 1)] > 0.0);
}

#[test]
fn duplicate_windows_and_sub_second_minority_do_not_split() {
    let mut dup_utts = vec![utt(0.0, 8.0, "one two three four")];
    let mut dup_units = vec![
        unit(0, 0.0, 7.0, 0),
        unit(0, 7.0, 8.0, 1),
        unit(0, 7.0, 8.0, 1),
        unit(0, 7.0, 8.0, 1),
    ];
    let mut dup_labels = HashMap::from([(0, 0), (1, 1), (2, 1), (3, 1)]);
    split_covered_utterances(
        &mut dup_utts,
        &mut dup_units,
        &mut dup_labels,
        SpeechSupport::default(),
    );
    assert_eq!(dup_utts.len(), 1);
    assert_eq!(
        label_durations(&dup_units, &dup_labels, SpeechSupport::default())[&(0, 1)],
        1.0
    );

    let mut short_utts = vec![utt(0.0, 3.0, "one two")];
    let mut short_units = vec![unit(0, 0.0, 2.2, 0), unit(0, 2.2, 3.0, 1)];
    let mut short_labels = HashMap::from([(0, 0), (1, 1)]);
    split_covered_utterances(
        &mut short_utts,
        &mut short_units,
        &mut short_labels,
        SpeechSupport::default(),
    );
    assert_eq!(short_utts.len(), 1);
}

#[test]
fn coverage_split_respects_embedding_distance_between_runs() {
    for (cos, expected_len) in [(0.9_f64, 1usize), (0.2, 2)] {
        let mut utterances = vec![utt(0.0, 8.0, "one two three four")];
        let mut units = vec![unit(0, 0.0, 6.0, 0), unit(0, 6.0, 8.0, 1)];
        units[1].embedding = vec![cos, (1.0 - cos * cos).sqrt()];
        let mut labels = HashMap::from([(0, 0), (1, 1)]);
        split_covered_utterances(
            &mut utterances,
            &mut units,
            &mut labels,
            SpeechSupport::default(),
        );
        assert_eq!(utterances.len(), expected_len, "cos={cos}");
    }
}

#[test]
fn rejection_preserves_cannot_link() {
    let units = vec![unit(0, 0.0, 60.0, 0), unit(1, 60.0, 62.9, 1)];
    let labels = reject_small_clusters(&units, &[0, 1], vec![0, 1], &[4.0, 2.9], &[(0, 1)], None);
    assert_ne!(labels.labels[0], labels.labels[1]);
}

#[test]
fn splits_textless_vad_turns_for_diarization() {
    let mut utterances = vec![utt(0.0, 8.0, "")];
    let mut units = vec![unit(0, 0.0, 6.0, 0), unit(0, 6.0, 8.0, 1)];
    let mut labels = HashMap::from([(0, 0), (1, 1)]);
    split_covered_utterances(
        &mut utterances,
        &mut units,
        &mut labels,
        SpeechSupport::default(),
    );
    assert_eq!(utterances.len(), 2);
    assert_eq!((utterances[0].end, utterances[1].start), (6.0, 6.0));
    assert!(utterances
        .iter()
        .all(|u| u.text.is_empty() && u.words.is_empty()));
    assert_eq!(units[1].utterance, 1);
}

struct SplitTurns {
    utterances: Vec<Utterance>,
    embs: Vec<Option<Vec<f64>>>,
    durs: Vec<f64>,
    labels: HashMap<usize, usize>,
    protected: HashMap<usize, usize>,
}

fn split_three_turns() -> SplitTurns {
    let mut utterances = vec![utt(0.0, 8.0, "")];
    let mut units = vec![
        unit(0, 0.0, 3.0, 0),
        unit(0, 3.0, 5.0, 1),
        unit(0, 5.0, 8.0, 0),
    ];
    let mut labels = HashMap::from([(0, 0), (1, 1), (2, 0)]);
    let protected = split_covered_utterances(
        &mut utterances,
        &mut units,
        &mut labels,
        SpeechSupport::default(),
    );
    assert_eq!(utterances.len(), 3);
    SplitTurns {
        utterances,
        embs: vec![
            Some(vec![1.0, 0.0]),
            Some(vec![0.65, (1.0_f64 - 0.65_f64.powi(2)).sqrt()]),
            Some(vec![1.0, 0.0]),
        ],
        durs: vec![3.0, 2.0, 3.0],
        labels: HashMap::from([(0, 0), (1, 1), (2, 0)]),
        protected,
    }
}

#[test]
fn significant_coverage_survives_mono_smoothing_and_single_local_segmentation() {
    let mut smooth = split_three_turns();
    super::super::smooth_labels_mono(
        &smooth.utterances,
        &smooth.embs,
        &smooth.durs,
        &[1.0; 3],
        &mut smooth.labels,
    );
    restore_protected(&mut smooth.labels, &smooth.protected);
    assert_ne!(smooth.labels[&0], smooth.labels[&1]);

    let mut assigned = split_three_turns();
    let segmentation = seg(vec![1; 500]);
    super::super::super::speaker_assignment::apply(
        &segmentation,
        &assigned.utterances,
        &assigned.embs,
        &assigned.durs,
        &[1.0; 3],
        &mut assigned.labels,
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        2,
    );
    restore_protected(&mut assigned.labels, &assigned.protected);
    assert_ne!(assigned.labels[&0], assigned.labels[&1]);
}

#[test]
fn sampled_short_majority_does_not_inflate_minority_share() {
    let mut units = Vec::new();
    let mut labels = Vec::new();
    for utterance in 0..51 {
        let start = utterance as f64 * 3.0;
        let (duration, label) = if utterance < 50 { (2.4, 0) } else { (2.9, 1) };
        for (from, to) in super::super::acoustic_windows::bounds(start, start + duration) {
            if to - from >= super::super::CORE_MIN_DUR {
                units.push(unit(utterance, from, to, label));
                labels.push(label);
            }
        }
    }
    let core: Vec<_> = (0..units.len()).collect();
    let weights: Vec<_> = units.iter().map(|unit| unit.dur).collect();
    let labels = reject_small_clusters(&units, &core, labels, &weights, &[], None);
    assert!(labels.labels.iter().all(|label| *label == labels.labels[0]));
}

#[test]
fn recovers_supported_speakers_and_remaps_cannot_link_after_outlier_removal() {
    let mut units = vec![
        unit(0, 0.0, 10.0, 0),
        unit(1, 10.0, 20.0, 1),
        unit(2, 20.0, 21.0, 0),
    ];
    units[2].embedding = vec![-std::f64::consts::FRAC_1_SQRT_2; 2];
    let validated = reject_small_clusters(
        &units,
        &[0, 1, 2],
        vec![0, 0, 1],
        &[4.0, 4.0, 1.0],
        &[],
        None,
    );
    assert_eq!(validated.core_units, vec![0, 1]);
    assert_ne!(validated.labels[0], validated.labels[1]);

    let mut remap_units = vec![
        unit(0, 0.0, 1.0, 0),
        unit(1, 1.0, 11.0, 0),
        unit(2, 11.0, 12.0, 1),
    ];
    remap_units[0].embedding = vec![-std::f64::consts::FRAC_1_SQRT_2; 2];
    let remapped = reject_small_clusters(
        &remap_units,
        &[0, 1, 2],
        vec![0, 1, 2],
        &[1.0, 4.0, 1.0],
        &[(1, 2)],
        None,
    );
    assert_eq!(remapped.core_units, vec![1, 2]);
    assert_ne!(remapped.labels[0], remapped.labels[1]);
}

#[test]
fn all_short_clusters_keep_largest_support_deterministically() {
    let units = vec![
        unit(0, 0.0, 0.5, 0),
        unit(1, 0.5, 1.5, 1),
        unit(2, 1.5, 2.5, 0),
    ];
    let validated = reject_small_clusters(
        &units,
        &[0, 1, 2],
        vec![0, 1, 2],
        &[0.5, 1.0, 1.0],
        &[],
        None,
    );
    assert_eq!(validated.core_units, vec![1]);
    assert_eq!(validated.labels, vec![0]);
}

#[test]
fn wall_time_does_not_validate_cluster_without_enough_vad_speech() {
    let units = vec![unit(0, 0.0, 10.0, 0), unit(1, 10.0, 12.0, 1)];
    let mut vad = vec![1.0; 375];
    vad[343..].fill(0.0);
    let validated = super::reject_small_clusters(
        &units,
        &[0, 1],
        vec![0, 1],
        &[4.0, 2.0],
        &[],
        SpeechSupport {
            vad_probs: Some(&vad),
            segmentation: None,
        },
        1..=8,
    );
    assert_eq!(validated.core_units, vec![0]);
}
