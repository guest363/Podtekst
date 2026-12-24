use super::*;

fn run_post_assign(
    embs: &[Option<Vec<f64>>],
    durs: &[f64],
    mut labels: HashMap<usize, usize>,
    separated: &[(usize, usize)],
    min_speakers: usize,
) -> HashMap<usize, usize> {
    let quals = vec![1.0; embs.len()];
    let sep: HashSet<(usize, usize)> = separated.iter().copied().collect();
    super::core::merge_duplicate_clusters_post_assign(
        -1,
        embs,
        durs,
        &quals,
        &mut labels,
        &mut [],
        &sep,
        min_speakers,
    );
    labels
}

#[test]
fn ch0_strong_echo_caps_speaker_assignment_to_existing_k() {
    let frame_sec = mr_ml::onnx::segmentation::FRAME_SAMPLES as f64 / 16_000.0;
    let mut classes = vec![1u8; 120];
    classes.extend(vec![2u8; 120]);
    let segmentation = seg(classes);
    let utts = vec![
        utt(0.0, 120.0 * frame_sec, "Участник 1", 0, "первая реплика"),
        utt(
            120.0 * frame_sec,
            240.0 * frame_sec,
            "Участник 1",
            0,
            "вторая реплика",
        ),
    ];
    let embs = vec![Some(vec![1.0, 0.0]), Some(vec![0.0, 1.0])];

    let mut uncapped = HashMap::from([(0usize, 0usize), (1, 0)]);
    let uncapped_max = super::core::assignment_max_speakers(&uncapped, 0, None);
    assert_eq!(uncapped_max, 0);
    crate::transcribe::speaker_assignment::apply(
        &segmentation,
        &utts,
        &embs,
        &[2.0, 2.0],
        &[1.0, 1.0],
        &mut uncapped,
        &HashSet::new(),
        &HashSet::new(),
        uncapped_max,
    );
    assert_eq!(uncapped.values().copied().collect::<HashSet<_>>().len(), 2);

    let mut strong_ev = echo_evidence(10.0, &[(0.0, 10.0, FrameClass::EchoOnly)]);
    strong_ev.prominence = crate::transcribe::echo::STRONG_PROMINENCE + 10.0;
    let mut capped = HashMap::from([(0usize, 0usize), (1, 0)]);
    let capped_max = super::core::assignment_max_speakers(&capped, 0, Some(&strong_ev));
    assert_eq!(capped_max, 1);
    crate::transcribe::speaker_assignment::apply(
        &segmentation,
        &utts,
        &embs,
        &[2.0, 2.0],
        &[1.0, 1.0],
        &mut capped,
        &HashSet::new(),
        &HashSet::new(),
        capped_max,
    );
    assert_eq!(capped.values().copied().collect::<HashSet<_>>().len(), 1);

    let two_clusters = HashMap::from([(0usize, 0usize), (1, 1)]);
    assert_eq!(
        super::core::assignment_max_speakers(&two_clusters, 0, Some(&strong_ev)),
        2
    );
    assert_eq!(
        super::core::assignment_max_speakers(&two_clusters, 1, Some(&strong_ev)),
        1
    );
}

#[test]
fn post_assign_merge_consolidates_duplicates_and_respects_bimodal_separation() {
    use crate::transcribe::speaker_assignment::SpeakerSpan;
    let embs = vec![
        Some(vec![1.0, 0.0, 0.0]),
        Some(vec![0.91, (1.0 - 0.91_f64 * 0.91).sqrt(), 0.0]),
        Some(vec![0.85, 0.0, (1.0 - 0.85_f64 * 0.85).sqrt()]),
    ];
    let mut label_of = HashMap::from([(0usize, 0usize), (1, 1), (2, 2)]);
    let mut voice_runs = vec![
        SpeakerSpan {
            start: 0.0,
            end: 5.0,
            label: 0,
        },
        SpeakerSpan {
            start: 5.0,
            end: 9.0,
            label: 1,
        },
        SpeakerSpan {
            start: 9.0,
            end: 17.0,
            label: 2,
        },
    ];
    super::core::merge_duplicate_clusters_post_assign(
        -1,
        &embs,
        &[10.0, 4.0, 8.0],
        &[1.0; 3],
        &mut label_of,
        &mut voice_runs,
        &HashSet::new(),
        1,
    );
    assert_eq!(
        (
            label_of[&0],
            label_of[&1],
            label_of[&2],
            voice_runs[1].label,
            voice_runs[2].label
        ),
        (0, 0, 2, 0, 2)
    );

    let mut min_keep = HashMap::from([(0usize, 0usize), (1, 1)]);
    super::core::merge_duplicate_clusters_post_assign(
        -1,
        &embs[..2],
        &[10.0, 4.0],
        &[1.0; 2],
        &mut min_keep,
        &mut voice_runs[..2],
        &HashSet::new(),
        2,
    );
    assert_eq!((min_keep[&0], min_keep[&1]), (0, 1));

    let bimodal = run_post_assign(
        &[
            Some(vec![1.0, 0.0]),
            Some(vec![1.0, 0.0]),
            Some(cos_vec(0.90)),
            Some(cos_vec(0.90)),
        ],
        &[6.0; 4],
        HashMap::from([(0, 0), (1, 0), (2, 1), (3, 1)]),
        &[(1, 0)],
        1,
    );
    assert_eq!((bimodal[&0], bimodal[&2]), (0, 1));

    let unimodal = run_post_assign(
        &[
            Some(vec![1.0, 0.0]),
            Some(vec![1.0, 0.0]),
            Some(vec![1.0, 0.0]),
            Some(cos_vec(0.60)),
        ],
        &[8.0, 8.0, 6.0, 6.0],
        HashMap::from([(0, 0), (1, 0), (2, 1), (3, 1)]),
        &[(0, 1)],
        1,
    );
    assert_eq!((unimodal[&0], unimodal[&2], unimodal[&3]), (0, 0, 0));

    let remap = run_post_assign(
        &[
            Some(vec![1.0, 0.0]),
            Some(vec![1.0, 0.0]),
            Some(cos_vec(0.90)),
            Some(cos_vec(0.90)),
            Some(cos_vec(0.90)),
        ],
        &[8.0, 8.0, 6.0, 6.0, 5.0],
        HashMap::from([(0, 0), (1, 0), (2, 1), (3, 1), (4, 2)]),
        &[(0, 2)],
        1,
    );
    assert_eq!((remap[&0], remap[&2], remap[&4]), (0, 1, 1));

    let single = run_post_assign(
        &[
            Some(vec![1.0, 0.0]),
            Some(vec![1.0, 0.0]),
            Some(cos_vec(0.90)),
        ],
        &[8.0, 8.0, 15.0],
        HashMap::from([(0, 0), (1, 0), (2, 1)]),
        &[(0, 1)],
        1,
    );
    assert_eq!(single[&2], 0);

    let clone_sim = run_post_assign(
        &[
            Some(vec![1.0, 0.0]),
            Some(vec![1.0, 0.0]),
            Some(cos_vec(0.93)),
            Some(cos_vec(0.93)),
        ],
        &[8.0, 8.0, 6.0, 6.0],
        HashMap::from([(0, 0), (1, 0), (2, 1), (3, 1)]),
        &[(0, 1)],
        1,
    );
    assert_eq!(clone_sim[&2], 0);
}
