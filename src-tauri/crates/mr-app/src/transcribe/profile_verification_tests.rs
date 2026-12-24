use std::collections::{HashMap, HashSet};

use mr_ml::{cosine_similarity, ClusterMatch, SpeakerProfile};

use super::super::clean_speech::SpeechSupport;
use super::super::test_support::{
    echo_frames, profile as base_profile, speaker_info, utt as base_utt,
};
use super::cards::{match_single_embedding, match_verified_embedding, update_verified_cards};
use super::labeling::{
    adopt_short_between_matched_neighbors, chain_inherit, contradicts, inherit_allowed,
    nearest_anonymous, should_split_matched_card, ChannelNeighbor, SHORT_FLIP_MARGIN,
};
use super::runner::verification_chunk;
use super::*;

fn profile(name: &str, score: f64) -> SpeakerProfile {
    base_profile(name, vec![score, (1.0 - score * score).sqrt()])
}

fn info(name: &str, matched: bool, embedding: Vec<f64>) -> SpeakerInfo {
    let mut s = speaker_info(name, Some(0), matched, Some(embedding));
    s.id = name.to_string();
    s.matched_name = None;
    s.similarity = 0.0;
    s.silhouette = 0.0;
    s
}

fn utterance(start: f64, end: f64, speaker: &str) -> Utterance {
    let mut u = base_utt(start, end, speaker, Some(0), "");
    u.text.clear();
    u
}

fn anon_at(name: &str, similarity: f64) -> SpeakerInfo {
    let angle = similarity.clamp(-1.0, 1.0).acos();
    info(name, false, vec![angle.cos(), angle.sin(), 0.0])
}

fn neighbor(speaker: &str, end: f64, matched: bool) -> ChannelNeighbor {
    ChannelNeighbor {
        speaker: speaker.to_string(),
        end,
        embedding: vec![1.0, 0.0],
        matched,
    }
}

fn run_synthetic(
    utterances: &mut Vec<Utterance>,
    infos: &mut Vec<SpeakerInfo>,
    channel: usize,
    samples: Vec<f32>,
    profiles: &[SpeakerProfile],
    embed: impl FnMut(&[f32]) -> Option<Vec<f64>>,
) {
    let channels = HashMap::from([(channel, samples)]);
    let views: HashMap<usize, &[f32]> =
        channels.iter().map(|(ch, b)| (*ch, b.as_slice())).collect();
    let no_vad = HashMap::new();
    run_with_embedder(
        utterances,
        infos,
        &channels,
        VerificationInput {
            samples: &views,
            vad: &no_vad,
            segmentations: &HashMap::new(),
            echo: None,
        },
        profiles,
        embed,
    );
}

#[test]
fn contradicts_profile_cases() {
    let ab = vec![profile("A", 0.5), profile("B", 0.8)];
    let close = vec![profile("A", 0.70), profile("B", 0.71)];
    let noisy = vec![profile("A", 0.5), profile("B", 0.5289)];
    for (assigned, profiles, margin, expected) in [
        ("A", ab.as_slice(), mr_ml::DEFAULT_MIN_MARGIN, true),
        ("B", ab.as_slice(), mr_ml::DEFAULT_MIN_MARGIN, false),
        ("A", close.as_slice(), mr_ml::DEFAULT_MIN_MARGIN, false),
        ("C", close.as_slice(), mr_ml::DEFAULT_MIN_MARGIN, false),
        (
            "A",
            &[profile("A", 0.2)][..],
            mr_ml::DEFAULT_MIN_MARGIN,
            true,
        ),
        ("A", noisy.as_slice(), SHORT_FLIP_MARGIN, false),
        ("A", noisy.as_slice(), mr_ml::DEFAULT_MIN_MARGIN, true),
        ("A", ab.as_slice(), SHORT_FLIP_MARGIN, true),
    ] {
        assert_eq!(
            contradicts(&[1.0, 0.0], assigned, profiles, margin),
            expected,
            "assigned={assigned} margin={margin}"
        );
    }
}

#[test]
fn changed_card_updates_embedding_and_clears_match() {
    let mut with_speech = vec![info("A", true, vec![1.0, 0.0])];
    with_speech[0].matched_name = Some("A".to_string());
    with_speech[0].matched_pack_id = Some("pack".to_string());
    with_speech[0].matched_pack_name = Some("Pack".to_string());
    with_speech[0].similarity = 0.9;
    with_speech[0].candidates = vec![("A".to_string(), 0.9)];
    let changed = HashSet::from(["A".to_string()]);

    update_verified_cards(
        &mut with_speech,
        &mut HashMap::new(),
        &changed,
        &[],
        &[utterance(0.0, 10.0, "A")],
    );
    let card = &with_speech[0];
    assert_eq!(card.embedding, Some(vec![1.0, 0.0]));
    assert!(!card.matched && card.matched_name.is_none());
    assert!(card.matched_pack_id.is_none() && card.matched_pack_name.is_none());
    assert_eq!(card.similarity, 0.0);
    assert!(card.candidates.is_empty());

    let mut without_speech = vec![info("A", true, vec![1.0, 0.0])];
    update_verified_cards(
        &mut without_speech,
        &mut HashMap::new(),
        &changed,
        &[],
        &[utterance(0.0, 10.0, "B")],
    );
    assert!(without_speech[0].embedding.is_none() && !without_speech[0].matched);
}

#[test]
fn nearest_anonymous_reuses_clear_match_and_skips_ambiguous() {
    let infos = vec![
        info("Собеседник 1", false, vec![1.0, 0.0, 0.0]),
        info("A", true, vec![1.0, 0.0, 0.0]),
        info("Другой", false, vec![0.0, 1.0, 0.0]),
    ];
    assert_eq!(
        nearest_anonymous(&infos, &[1.0, 0.0, 0.0], "Исходный"),
        Some("Собеседник 1")
    );
    assert_eq!(
        nearest_anonymous(&infos, &[0.0, 0.0, 1.0], "Исходный"),
        None
    );
    assert_eq!(
        nearest_anonymous(&infos, &[1.0, 0.0, 0.0], "Собеседник 1"),
        None
    );

    let ambiguous = vec![anon_at("Собеседник 1", 0.57), anon_at("Собеседник 2", 0.56)];
    assert_eq!(
        nearest_anonymous(&ambiguous, &[1.0, 0.0, 0.0], "Исходный"),
        None
    );

    let clear = vec![anon_at("Собеседник 1", 0.9), anon_at("Собеседник 2", 0.55)];
    assert_eq!(
        nearest_anonymous(&clear, &[1.0, 0.0, 0.0], "Исходный"),
        Some("Собеседник 1")
    );
}

#[test]
fn continuation_chain_rules() {
    let matched_prev = neighbor("A", 10.0, true);
    let unmatched_prev = neighbor("A", 10.0, false);
    let close_utt = utterance(11.0, 13.0, "Собеседник 1");
    let far_utt = utterance(13.0, 15.0, "Собеседник 1");
    let other_vec = [0.3, 0.91f64.sqrt()];

    assert!(chain_inherit(&matched_prev, &close_utt, &[0.8, 0.6]));
    assert!(!chain_inherit(&unmatched_prev, &close_utt, &[0.8, 0.6]));
    assert!(!chain_inherit(&matched_prev, &close_utt, &other_vec));
    assert!(!chain_inherit(&matched_prev, &far_utt, &[1.0, 0.0]));

    let own = utterance(11.0, 13.0, "B");
    assert!(!inherit_allowed(
        true,
        Some(&matched_prev),
        &own,
        &[1.0, 0.0]
    ));
    assert!(inherit_allowed(
        false,
        Some(&matched_prev),
        &own,
        &[1.0, 0.0]
    ));
}

#[test]
fn echo_only_region_is_not_verified_on_mic_but_kept_on_system() {
    use crate::transcribe::echo::FrameClass;
    let win = mr_ml::onnx::vad::VAD_WINDOW as f64 / 16000.0;
    let evidence = echo_frames(
        vec![FrameClass::EchoOnly; (4.0 / win).ceil() as usize],
        12.0,
    );
    let samples = vec![0.2f32; 16000 * 4];
    assert!(verification_chunk(
        &samples,
        SpeechSupport::default(),
        Some(&evidence),
        0,
        0.0,
        4.0
    )
    .is_none());
    let ch1 = verification_chunk(
        &samples,
        SpeechSupport::default(),
        Some(&evidence),
        1,
        0.0,
        4.0,
    )
    .expect("речь системного канала не режется маской эха микрофона");
    assert_eq!(ch1.len(), 16000 * 4);
}

#[test]
fn verification_chunk_masks_silence_by_vad() {
    let samples = vec![0.2f32; 16000 * 4];
    let win = mr_ml::onnx::vad::VAD_WINDOW;
    let mut probs = vec![0.0f32; samples.len() / win];
    let half = probs.len() / 2;
    probs[half..].fill(1.0);
    let support = SpeechSupport {
        vad_probs: Some(&probs),
        segmentation: None,
    };
    let chunk = verification_chunk(&samples, support, None, 0, 0.0, 4.0).expect("речь есть");
    assert!((chunk.len() as f64 / 16000.0 - 2.0).abs() < 0.1);
}

#[test]
fn finalize_merges_reassigned_same_channel_fragments_after_dedupe() {
    let mut u1 = utterance(0.0, 2.0, "Спикер A");
    u1.channel = Some(1);
    u1.text = "альфа бета".to_string();
    let mut echo = utterance(0.2, 2.2, "Спикер B");
    echo.channel = Some(0);
    echo.text = "альфа бета".to_string();
    let mut u2 = utterance(2.5, 4.5, "Спикер A");
    u2.channel = Some(1);
    u2.text = "гамма дельта".to_string();
    let mut delayed_echo = utterance(2.7, 5.1, "Спикер A");
    delayed_echo.channel = Some(0);
    delayed_echo.text = "гамма дельта".to_string();
    let mut next = utterance(4.7, 6.0, "Спикер B");
    next.channel = Some(1);
    next.text = "эпсилон".to_string();

    let mut utterances = vec![u1, echo, u2, delayed_echo, next];
    let mut infos = vec![
        info("Спикер A", true, vec![1.0, 0.0]),
        info("Спикер B", true, vec![0.0, 1.0]),
    ];
    infos[0].channel = Some(1);
    let channels = HashMap::from([
        (0usize, vec![0.05f32; 16000 * 7]),
        (1usize, vec![0.3f32; 16000 * 7]),
    ]);

    finalize_verified_utterances(&mut utterances, &mut infos, &channels, None);
    assert_eq!(utterances.len(), 2, "{utterances:?}");
    assert_eq!(
        (utterances[0].speaker.as_str(), utterances[0].channel),
        ("Спикер A", Some(1))
    );
    assert_eq!(utterances[0].text, "альфа бета гамма дельта");
    assert_eq!((utterances[0].start, utterances[0].end), (0.0, 4.5));
    assert!(utterances[0].end <= utterances[1].start);
    assert_eq!((infos[0].samples.len(), infos[0].samples[0].end), (1, 4.5));
}

#[test]
fn short_utterance_is_adopted_by_agreeing_neighbors() {
    let mut utterances = vec![
        utterance(0.0, 2.0, "A"),
        utterance(2.5, 3.5, "B"),
        utterance(3.18, 4.09, "Микс"),
        utterance(5.64, 7.5, "A"),
    ];
    utterances[1].channel = Some(1);
    let infos = vec![info("A", true, vec![1.0, 0.0, 0.0])];
    assert_eq!(
        adopt_short_between_matched_neighbors(&mut utterances, &infos, &HashSet::new()),
        1
    );
    assert_eq!(
        (utterances[2].speaker.as_str(), utterances[2].silhouette),
        ("A", 0.0)
    );
}

#[test]
fn disagreeing_and_unmatched_neighbors_do_not_adopt_short_utterance() {
    let mut different = vec![
        utterance(0.0, 2.0, "A"),
        utterance(3.0, 3.8, "Микс"),
        utterance(5.0, 7.0, "B"),
    ];
    let matched_both = vec![
        info("A", true, vec![1.0, 0.0, 0.0]),
        info("B", true, vec![0.0, 1.0, 0.0]),
    ];
    assert_eq!(
        adopt_short_between_matched_neighbors(&mut different, &matched_both, &HashSet::new()),
        0
    );
    assert_eq!(different[1].speaker, "Микс");

    let mut unmatched = vec![
        utterance(0.0, 2.0, "A"),
        utterance(3.0, 3.8, "Микс"),
        utterance(5.0, 7.0, "A"),
    ];
    let anon = vec![info("A", false, vec![1.0, 0.0, 0.0])];
    assert_eq!(
        adopt_short_between_matched_neighbors(&mut unmatched, &anon, &HashSet::new()),
        0
    );
    assert_eq!(unmatched[1].speaker, "Микс");
}

#[test]
fn abandoned_mix_card_is_adopted_but_stable_matched_card_is_not() {
    let base = vec![
        utterance(0.0, 2.0, "B"),
        utterance(3.0, 3.8, "Микс"),
        utterance(5.0, 7.0, "B"),
    ];
    let infos = vec![
        info("B", true, vec![1.0, 0.0, 0.0]),
        info("Микс", true, vec![0.0, 1.0, 0.0]),
    ];
    let abandoned = HashSet::from(["Микс".to_string()]);

    let mut adopted = base.clone();
    assert_eq!(
        adopt_short_between_matched_neighbors(&mut adopted, &infos, &abandoned),
        1
    );
    assert_eq!(adopted[1].speaker, "B");

    let mut stable = base;
    assert_eq!(
        adopt_short_between_matched_neighbors(&mut stable, &infos, &HashSet::new()),
        0
    );
    assert_eq!(stable[1].speaker, "Микс");
}

#[test]
fn noisy_below_threshold_matched_cluster_is_not_split_into_phantom() {
    let mild_noise = vec![profile("A", 0.43), profile("B", 0.41)];
    let unmatched = match_single_embedding(&[1.0, 0.0], None, &mild_noise);
    assert!(!unmatched.matched);
    assert!(!should_split_matched_card(
        &[1.0, 0.0],
        "A",
        &mild_noise,
        &unmatched,
        mr_ml::DEFAULT_MIN_MARGIN
    ));

    let unsupported = vec![profile("A", 0.2)];
    let empty = match_single_embedding(&[1.0, 0.0], None, &unsupported);
    assert!(should_split_matched_card(
        &[1.0, 0.0],
        "A",
        &unsupported,
        &empty,
        mr_ml::DEFAULT_MIN_MARGIN
    ));

    let ambiguous_alt = vec![
        profile("A", 0.45),
        profile("B", 0.55),
        profile("C", 0.53),
        profile("D", 0.51),
        profile("E", 0.49),
    ];
    assert!(contradicts(
        &[1.0, 0.0],
        "A",
        &ambiguous_alt,
        mr_ml::DEFAULT_MIN_MARGIN
    ));
    let tied = match_single_embedding(&[1.0, 0.0], None, &ambiguous_alt);
    assert!(!tied.matched && tied.name.is_none());
    assert!(should_split_matched_card(
        &[1.0, 0.0],
        "A",
        &ambiguous_alt,
        &tied,
        mr_ml::DEFAULT_MIN_MARGIN
    ));
}

#[test]
fn partial_split_of_unmatched_remote_cluster_keeps_remaining_embedding_and_candidates() {
    let profiles = vec![profile("A", 1.0)];
    let mut utterances = vec![
        base_utt(0.0, 2.5, "Собеседник 1", Some(1), "раз два"),
        base_utt(5.0, 7.5, "Собеседник 1", Some(1), "три четыре"),
    ];
    let mut card = info("Собеседник 1", false, vec![0.8, 0.6]);
    card.channel = Some(1);
    let mut infos = vec![card];
    let mut samples = vec![0.2f32; 16000 * 8];
    samples[16000 * 5..].fill(-0.2);
    let remaining_vec = vec![0.42, (1.0f64 - 0.42 * 0.42).sqrt()];
    let embed_vec = remaining_vec.clone();
    run_synthetic(
        &mut utterances,
        &mut infos,
        1,
        samples,
        &profiles,
        move |chunk| {
            if chunk[0] > 0.0 {
                Some(vec![1.0, 0.0])
            } else {
                Some(embed_vec.clone())
            }
        },
    );
    super::super::diarize::refresh_speaker_stats(&mut infos, &utterances);

    assert_eq!(
        (
            utterances.len(),
            utterances[0].speaker.as_str(),
            utterances[1].speaker.as_str()
        ),
        (2, "A", "Собеседник 1")
    );
    let remaining = infos
        .iter()
        .find(|i| i.name == "Собеседник 1")
        .expect("карточка");
    assert!(!remaining.matched);
    let rem_emb = remaining.embedding.as_ref().expect("эмбеддинг");
    assert!(cosine_similarity(rem_emb, &remaining_vec) > 0.9999);
    assert_eq!(remaining.candidates.len(), 1);
    assert_eq!(remaining.candidates[0].0, "A");
}

#[test]
fn colliding_unmatched_label_cannot_claim_short_flip_and_upgrades_on_full_match() {
    let profiles = vec![profile("A", 1.0), profile("B", 0.0)];
    let mut utterances = vec![
        base_utt(0.0, 1.7, "A", Some(1), "короткая"),
        base_utt(5.0, 7.5, "A", Some(1), "длинная"),
    ];
    let mut card_a = info("A", true, vec![1.0, 0.0]);
    card_a.channel = Some(1);
    let mut card_b = info("B", false, vec![1.0, 0.0]);
    card_b.channel = Some(1);
    let mut infos = vec![card_a, card_b];
    run_synthetic(
        &mut utterances,
        &mut infos,
        1,
        vec![0.2f32; 16000 * 8],
        &profiles,
        |_| Some(vec![0.0, 1.0]),
    );

    assert_eq!(utterances[0].speaker, "Собеседник 1");
    assert_eq!(utterances[1].speaker, "B");
    assert!(infos.iter().find(|i| i.name == "B").expect("B").matched);
}

#[test]
fn unmatched_remote_long_utterance_prefers_direct_profile_over_chain_inherit() {
    let profiles = vec![profile("A", 1.0), profile("B", 0.55)];
    let mut utterances = vec![
        base_utt(0.0, 2.5, "A", Some(1), "первая"),
        base_utt(3.0, 5.5, "Собеседник 1", Some(1), "вторая"),
        base_utt(6.7, 8.4, "Собеседник 2", Some(1), "третья"),
    ];
    let mut card_a = info("A", true, vec![1.0, 0.0]);
    card_a.channel = Some(1);
    let b_emb = vec![0.55, (1.0f64 - 0.55 * 0.55).sqrt()];
    let mut card_u1 = info("Собеседник 1", false, b_emb.clone());
    card_u1.channel = Some(1);
    let mut card_u2 = info("Собеседник 2", false, b_emb);
    card_u2.channel = Some(1);
    let mut infos = vec![card_a, card_u1, card_u2];
    let mut samples = vec![0.2f32; 16000 * 9];
    samples[16000 * 3..].fill(-0.2);
    let b_vec = profiles[1].embedding.clone();
    run_synthetic(
        &mut utterances,
        &mut infos,
        1,
        samples,
        &profiles,
        |chunk| {
            if chunk[0] > 0.0 {
                Some(vec![1.0, 0.0])
            } else {
                Some(b_vec.clone())
            }
        },
    );

    assert_eq!(
        (
            utterances[0].speaker.as_str(),
            utterances[1].speaker.as_str(),
            utterances[2].speaker.as_str()
        ),
        ("A", "B", "B")
    );
}

fn axis_vec(first: f64, dim: usize) -> Vec<f64> {
    let mut v = vec![0.0; 8];
    v[0] = first;
    if dim != 0 {
        v[dim] = (1.0 - first * first).sqrt();
    }
    v
}

fn axis_profile(name: &str, first: f64, dim: usize) -> SpeakerProfile {
    base_profile(name, axis_vec(first, dim))
}

fn cohort_rejected_profiles() -> Vec<SpeakerProfile> {
    let mut a = axis_profile("A", 0.58, 1);
    a.pack_id = "pack-1".to_string();
    a.pack_name = "Пакет 1".to_string();
    vec![
        a,
        axis_profile("B", 0.56, 2),
        axis_profile("C", 0.53, 3),
        axis_profile("D", 0.52, 4),
        axis_profile("E", 0.51, 5),
    ]
}

fn match_verified(
    embedding: &[f64],
    profiles: &[SpeakerProfile],
    infos: &[SpeakerInfo],
) -> ClusterMatch {
    match_verified_embedding(
        embedding,
        None,
        profiles,
        infos,
        &HashSet::new(),
        &HashMap::new(),
    )
}

#[test]
fn cohort_rejected_candidate_is_confirmed_by_local_matched_card() {
    let profiles = cohort_rejected_profiles();
    let query = axis_vec(1.0, 0);
    assert!(!match_single_embedding(&query, None, &profiles).matched);

    let infos = vec![info("A", true, axis_vec(0.71, 1))];
    let fallback = match_verified(&query, &profiles, &infos);
    assert!(fallback.matched);
    assert_eq!(fallback.name.as_deref(), Some("A"));
    assert_eq!(fallback.pack_id.as_deref(), Some("pack-1"));
    assert_eq!(fallback.pack_name.as_deref(), Some("Пакет 1"));
}

#[test]
fn cohort_rejected_fallback_requires_confirmed_local_card_and_cosine() {
    let profiles = cohort_rejected_profiles();
    let query = axis_vec(1.0, 0);
    let mut no_emb = info("A", true, query.clone());
    no_emb.embedding = None;
    for infos in [
        vec![info("A", true, axis_vec(0.50, 1))],
        vec![info("B", true, query.clone())],
        vec![info("A", false, query.clone())],
        vec![no_emb],
        vec![],
    ] {
        assert!(!match_verified(&query, &profiles, &infos).matched);
    }
}

#[test]
fn local_card_fallback_never_bypasses_similarity_or_margin() {
    let query = axis_vec(1.0, 0);
    let infos = vec![info("A", true, query.clone())];
    for profiles in [
        vec![axis_profile("A", 0.44, 1)],
        vec![axis_profile("A", 0.4496, 1)],
        vec![axis_profile("A", 0.55, 1), axis_profile("B", 0.54, 2)],
        vec![
            axis_profile("A", 0.55, 1),
            axis_profile("B", 0.5354, 2),
            axis_profile("C", 0.53, 3),
            axis_profile("D", 0.52, 4),
            axis_profile("E", 0.51, 5),
        ],
    ] {
        assert!(!match_verified(&query, &profiles, &infos).matched);
    }
}

#[test]
fn abandoned_matched_card_cannot_confirm_cohort_rejected_fallback() {
    let profiles = cohort_rejected_profiles();
    let query = axis_vec(1.0, 0);
    let a_local = axis_vec(0.71, 1);
    let changed = HashSet::from(["A".to_string()]);
    let infos = vec![info("A", true, a_local.clone())];
    assert!(
        !match_verified_embedding(&query, None, &profiles, &infos, &changed, &HashMap::new())
            .matched
    );
    let active_verified = HashMap::from([("A".to_string(), vec![(a_local.clone(), 3.0)])]);
    assert!(
        match_verified_embedding(&query, None, &profiles, &infos, &changed, &active_verified)
            .matched
    );

    let mut utterances = vec![
        base_utt(0.0, 3.0, "A", Some(1), ""),
        base_utt(5.0, 9.0, "Собеседник 1", Some(1), ""),
    ];
    let mut run_infos = vec![
        {
            let mut c = info("A", true, a_local);
            c.channel = Some(1);
            c
        },
        {
            let mut c = info("B", true, axis_vec(0.0, 2));
            c.channel = Some(1);
            c
        },
        {
            let mut c = info("Собеседник 1", false, axis_vec(0.5, 6));
            c.channel = Some(1);
            c
        },
    ];
    let mut samples = vec![0.2f32; 16000 * 10];
    samples[16000 * 4..].fill(-0.2);
    run_synthetic(
        &mut utterances,
        &mut run_infos,
        1,
        samples,
        &profiles,
        move |chunk| {
            if chunk[0] > 0.0 {
                Some(axis_vec(0.0, 2))
            } else {
                Some(query.clone())
            }
        },
    );

    assert_eq!(
        (
            utterances[0].speaker.as_str(),
            utterances[1].speaker.as_str()
        ),
        ("B", "Собеседник 1")
    );
    assert!(!run_infos.iter().any(|i| i.name == "A" && i.matched));
}

#[test]
fn both_verification_branches_use_local_card_fallback() {
    let profiles = cohort_rejected_profiles();
    let query = axis_vec(1.0, 0);
    let a_local = axis_vec(0.71, 1);
    let mut utterances = vec![
        base_utt(0.0, 3.0, "A", Some(1), ""),
        base_utt(5.0, 9.0, "B", Some(1), ""),
        base_utt(11.0, 15.0, "Собеседник 1", Some(1), ""),
    ];
    let mut infos = vec![
        {
            let mut c = info("A", true, a_local.clone());
            c.channel = Some(1);
            c
        },
        {
            let mut c = info("B", true, axis_vec(0.0, 2));
            c.channel = Some(1);
            c
        },
        {
            let mut c = info("Собеседник 1", false, axis_vec(0.5, 6));
            c.channel = Some(1);
            c
        },
    ];
    let mut samples = vec![0.2f32; 16000 * 16];
    samples[16000 * 4..].fill(-0.2);
    run_synthetic(
        &mut utterances,
        &mut infos,
        1,
        samples,
        &profiles,
        move |chunk| {
            if chunk[0] > 0.0 {
                Some(a_local.clone())
            } else {
                Some(query.clone())
            }
        },
    );

    assert_eq!(utterances.len(), 3);
    assert!(utterances.iter().all(|u| u.speaker == "A"));
    assert!(infos
        .iter()
        .find(|i| i.name == "A")
        .is_some_and(|i| i.matched));
    assert!(infos
        .iter()
        .find(|i| i.name == "B")
        .is_some_and(|i| !i.matched && i.embedding.is_none()));
    assert!(infos
        .iter()
        .find(|i| i.name == "Собеседник 1")
        .is_some_and(|i| !i.matched && i.embedding.is_none()));
}

#[test]
fn single_short_unmatched_split_reverts_to_matched_card() {
    let profiles = vec![axis_profile("A", 1.0, 0)];
    let a_vec = axis_vec(1.0, 0);
    let outlier = axis_vec(0.0, 1);
    let mut u1 = utterance(9.0, 11.5, "A");
    u1.silhouette = 0.25;
    let mut utterances = vec![utterance(0.0, 4.0, "A"), u1, utterance(17.0, 21.0, "A")];
    let mut infos = vec![info("A", true, a_vec.clone())];
    let mut samples = vec![0.2f32; 16000 * 22];
    samples[16000 * 9..16000 * 12].fill(-0.2);
    run_synthetic(
        &mut utterances,
        &mut infos,
        0,
        samples,
        &profiles,
        move |chunk| {
            if chunk[0] < 0.0 {
                Some(outlier.clone())
            } else {
                Some(a_vec.clone())
            }
        },
    );

    assert_eq!(infos.len(), 1);
    assert!(infos[0].matched && infos[0].name == "A");
    assert!(utterances.iter().all(|u| u.speaker == "A"));
    assert_eq!(utterances[1].silhouette, 0.25);
}

#[test]
fn repeated_unmatched_splits_keep_new_anonymous_card() {
    let profiles = vec![axis_profile("A", 1.0, 0)];
    let a_vec = axis_vec(1.0, 0);
    let guest = axis_vec(0.0, 1);
    let mut utterances = vec![
        utterance(0.0, 4.0, "A"),
        utterance(9.0, 11.5, "A"),
        utterance(17.0, 19.5, "A"),
    ];
    let mut infos = vec![info("A", true, a_vec.clone())];
    let mut samples = vec![0.2f32; 16000 * 20];
    samples[16000 * 9..16000 * 20].fill(-0.2);
    run_synthetic(
        &mut utterances,
        &mut infos,
        0,
        samples,
        &profiles,
        move |chunk| {
            if chunk[0] < 0.0 {
                Some(guest.clone())
            } else {
                Some(a_vec.clone())
            }
        },
    );

    assert_eq!(infos.len(), 2);
    assert_eq!(
        utterances
            .iter()
            .map(|u| u.speaker.as_str())
            .collect::<Vec<_>>(),
        vec!["A", "Собеседник 1", "Собеседник 1"]
    );
}

#[test]
fn short_phrase_mid_sim_does_not_open_new_profile_card() {
    let a_vec = vec![1.0, 0.0, 0.0, 0.0];
    let b_mid = vec![0.0, 0.52, (1.0f64 - 0.52 * 0.52).sqrt(), 0.0];
    let b_high = vec![0.0, 0.65, (1.0f64 - 0.65 * 0.65).sqrt(), 0.0];
    let q_b = vec![0.0, 1.0, 0.0, 0.0];

    let run_case = |b_emb: Vec<f64>, text: &str, existing_b: bool| -> String {
        let profiles = vec![base_profile("A", a_vec.clone()), base_profile("B", b_emb)];
        let mut utterances = vec![
            base_utt(
                0.0,
                6.0,
                "A",
                Some(0),
                "длинная первая реплика основного спикера",
            ),
            base_utt(8.0, 14.0, "A", Some(0), text),
        ];
        let mut infos = vec![info("A", true, a_vec.clone())];
        if existing_b {
            infos.push(info("B", true, q_b.clone()));
        }
        let mut samples = vec![0.2f32; 16000 * 15];
        samples[16000 * 8..].fill(-0.2);
        let a_copy = a_vec.clone();
        let q_copy = q_b.clone();
        run_synthetic(
            &mut utterances,
            &mut infos,
            0,
            samples,
            &profiles,
            move |chunk| {
                if chunk[0] < 0.0 {
                    Some(q_copy.clone())
                } else {
                    Some(a_copy.clone())
                }
            },
        );
        utterances[1].speaker.clone()
    };

    assert_eq!(
        run_case(b_mid.clone(), "раз два три", false),
        "Собеседник 1"
    );
    assert_eq!(
        run_case(b_mid.clone(), "раз два три четыре пять шесть", false),
        "B"
    );
    assert_eq!(run_case(b_high, "раз два три", false), "B");
    assert_eq!(run_case(b_mid, "раз два три", true), "B");
}
