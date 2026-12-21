use std::collections::{HashMap, HashSet};

use crate::transcribe::clean_speech::SpeechSupport;
use crate::transcribe::echo::FrameClass;
use crate::transcribe::test_support::{
    echo_evidence as base_echo, profile, seg, speaker_info, utt as base_utt, words,
};
use crate::transcribe::{SpeakerInfo, Utterance};

use super::constraint_links::cannot_link_units;
use super::coverage::restore_protected;
use super::profiles::{eligible_clusters, pick_samples, reassign_short_replies};
use super::reconcile::{
    dedupe_cross_channel, merge_utterances, reconcile_channels, refresh_speaker_stats,
};
use super::segments::{
    fill_labels_by_time, fill_unit_labels_by_time, group_segments, merge_quiet_short_with_evidence,
    merge_tiny_clusters, promote_unmatched_utterances, promoted_utterances, short_unit_matches,
    smooth_labels_mono,
};
use super::split::{
    local_region, speaker_change_cuts, split_at_pauses, split_by_word_pauses,
    split_utterance_by_bounds, split_window_region,
};
use super::split::{refine_ch1_utterances, refine_ch1_with_verifier};
use super::text::{move_boundary_words, words_match};
use super::{
    merge_quiet_short, read_profiles_file, split_words_by_bounds, text_similarity, AcoustUnit,
    MIN_LOCAL_EMBED_SEC,
};

fn info(name: &str, ch: i32, emb: Vec<f64>, count: usize, sec: f64) -> SpeakerInfo {
    let mut s = speaker_info(name, Some(ch), false, Some(emb));
    s.similarity = 0.0;
    s.silhouette = 0.0;
    s.utterances_count = count;
    s.total_speech_sec = sec;
    s
}

fn utt(start: f64, end: f64, speaker: &str, ch: i32, text: &str) -> Utterance {
    base_utt(start, end, speaker, Some(ch), text)
}

fn plain_utt(start: f64, end: f64, text: &str) -> Utterance {
    let mut u = base_utt(start, end, "X", None, text);
    u.diarized = false;
    u.silhouette = 0.0;
    u
}

fn acoust_unit(utterance: usize, start: f64, end: f64, embedding: Vec<f64>) -> AcoustUnit {
    AcoustUnit {
        utterance,
        start,
        end,
        dur: end - start,
        quality: 1.0,
        embedding,
    }
}

fn cos_vec(c: f64) -> Vec<f64> {
    vec![c, (1.0 - c * c).sqrt()]
}

fn echo_evidence(
    total_sec: f64,
    spans: &[(f64, f64, FrameClass)],
) -> crate::transcribe::echo::EchoEvidence {
    base_echo(total_sec, spans, 12.0)
}

fn speech_with_pauses(total_sec: f64, pauses_sec: &[(f64, f64)]) -> Vec<f32> {
    let sr = 16_000usize;
    let mut samples = vec![0.1f32; (total_sec * sr as f64) as usize];
    for &(start, end) in pauses_sec {
        let lo = (start * sr as f64) as usize;
        let hi = (end * sr as f64) as usize;
        samples[lo..hi].fill(0.0);
    }
    samples
}

fn fill_tone(samples: &mut [f32], start_s: f64, end_s: f64, amp: f32) {
    let lo = (start_s * 16_000.0) as usize;
    let hi = (end_s * 16_000.0) as usize;
    for (i, slot) in samples[lo..hi].iter_mut().enumerate() {
        *slot = amp * (std::f32::consts::TAU * 300.0 * i as f32 / 16_000.0).sin();
    }
}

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
fn boundary_words_move_and_deduplicate() {
    let mut first = utt(0.0, 2.0, "A", 1, "один два три");
    first.words = words(&[("один", 0.1, 0.6), ("два", 0.7, 1.2), ("три", 2.1, 2.5)]);
    let mut second = utt(2.0, 4.0, "B", 1, "четыре");
    second.words = words(&[("четыре", 2.6, 3.2)]);
    let mut utts = vec![first.clone(), second];
    move_boundary_words(&mut utts);
    assert_eq!(
        (
            utts.len(),
            utts[0].text.as_str(),
            utts[1].text.as_str(),
            utts[1].words.len()
        ),
        (2, "один два", "три четыре", 2)
    );

    let mut dup_second = utt(2.0, 4.0, "B", 1, "три четыре");
    dup_second.words = words(&[("три", 2.6, 3.0), ("четыре", 3.1, 3.6)]);
    let mut dup_utts = vec![first, dup_second];
    move_boundary_words(&mut dup_utts);
    assert_eq!(
        (
            dup_utts.len(),
            dup_utts[0].text.as_str(),
            dup_utts[1].text.as_str(),
            dup_utts[1].words.len()
        ),
        (2, "один два", "три четыре", 2)
    );
}

#[test]
fn move_boundary_words_updates_next_start() {
    let mut u1 = utt(0.0, 2.0, "A", 0, "раз два три");
    u1.words = words(&[("раз", 0.2, 0.6), ("два", 0.7, 1.2), ("три", 1.96, 2.0)]);
    let mut u2 = utt(2.1, 3.0, "A", 0, "четыре");
    u2.words = words(&[("четыре", 2.15, 2.8)]);
    let mut utts = vec![u1, u2];
    move_boundary_words(&mut utts);
    assert_eq!(utts.len(), 2);
    assert!(utts[1].start <= utts[1].words[0].start_sec);
}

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
fn merges_same_voice_from_both_channels_and_averages_embeddings() {
    let mut infos = vec![
        info("Участник 2", 0, vec![1.0, 0.0, 0.0], 1, 4.0),
        info("Собеседник 1", 1, vec![1.0, 0.0, 0.0], 1, 4.0),
    ];
    let mut utts = vec![
        utt(1.0, 5.0, "Участник 2", 0, "привет как дела"),
        utt(1.2, 5.2, "Собеседник 1", 1, "привет как дела"),
    ];
    reconcile_channels(&mut infos, &mut utts);
    assert_eq!(
        (
            infos.len(),
            infos[0].name.as_str(),
            utts[0].speaker.as_str()
        ),
        (1, "Собеседник 1", "Собеседник 1")
    );
    dedupe_cross_channel(&mut utts, &[], &HashMap::new());
    assert_eq!((utts.len(), utts[0].channel), (1, Some(1)));

    let a = mr_ml::l2_normalize(&[1.0, 0.0]);
    let b = mr_ml::l2_normalize(&[0.9, 0.1]);
    let mut weighted_infos = vec![
        info("Участник 2", 0, a.clone(), 1, 1.0),
        info("Собеседник 1", 1, b.clone(), 1, 9.0),
    ];
    let mut weighted_utts = vec![
        utt(1.0, 5.0, "Участник 2", 0, "нейтральная тестовая фраза"),
        utt(1.0, 5.0, "Собеседник 1", 1, "нейтральная тестовая фраза"),
    ];
    reconcile_channels(&mut weighted_infos, &mut weighted_utts);
    assert_eq!(weighted_infos.len(), 1);
    let embedding = weighted_infos[0].embedding.clone().expect("центроид");
    let expected = mr_ml::weighted_centroid(&[a, b], &[1.0, 9.0]);
    assert!(mr_ml::cosine_similarity(&embedding, &expected) > 0.999);
}

#[test]
fn dedupe_cross_channel_cases() {
    let mut echo_utts = vec![
        utt(1.0, 5.0, "Спикер B", 1, "нейтральная тестовая фраза"),
        utt(1.1, 5.1, "Спикер A", 0, "нейтральная тестовая фраза"),
    ];
    dedupe_cross_channel(&mut echo_utts, &[], &HashMap::new());
    assert_eq!(
        (
            echo_utts.len(),
            echo_utts[0].speaker.as_str(),
            echo_utts[0].channel
        ),
        (1, "Спикер B", Some(1))
    );

    let mut a = info("Спикер A", 0, vec![1.0, 0.0], 5, 10.0);
    a.matched = true;
    let mut b = info("Спикер B", 1, vec![0.0, 1.0], 5, 10.0);
    b.matched = true;
    let mut matched_both = vec![
        utt(1.0, 5.0, "Спикер B", 1, "нейтральная тестовая фраза"),
        utt(1.1, 5.1, "Спикер A", 0, "нейтральная тестовая фраза"),
    ];
    dedupe_cross_channel(&mut matched_both, &[a.clone(), b], &HashMap::new());
    assert_eq!(matched_both.len(), 2);

    let louder_ch0 = HashMap::from([
        (0usize, vec![0.5f32; 16_000 * 6]),
        (1usize, vec![0.1f32; 16_000 * 6]),
    ]);
    let mut loud_utts = vec![
        utt(1.0, 5.0, "Спикер B", 1, "нейтральная тестовая фраза"),
        utt(1.1, 5.1, "Спикер A", 0, "нейтральная тестовая фраза"),
    ];
    dedupe_cross_channel(&mut loud_utts, &[], &louder_ch0);
    assert_eq!(
        (
            loud_utts.len(),
            loud_utts[0].speaker.as_str(),
            loud_utts[0].channel
        ),
        (1, "Спикер A", Some(0))
    );

    let louder_ch1 = HashMap::from([
        (0usize, vec![0.1f32; 16_000 * 6]),
        (1usize, vec![0.5f32; 16_000 * 6]),
    ]);
    let mut matched_beats_loud = vec![
        utt(1.0, 5.0, "Собеседник 1", 1, "нейтральная тестовая фраза"),
        utt(1.1, 5.1, "Спикер A", 0, "нейтральная тестовая фраза"),
    ];
    dedupe_cross_channel(&mut matched_beats_loud, &[a], &louder_ch1);
    assert_eq!(
        (
            matched_beats_loud.len(),
            matched_beats_loud[0].speaker.as_str(),
            matched_beats_loud[0].channel
        ),
        (1, "Спикер A", Some(0))
    );

    let mut backchannel = vec![
        utt(
            1.0,
            5.0,
            "Спикер B",
            1,
            "длинная нейтральная тестовая фраза",
        ),
        utt(2.0, 2.5, "Спикер A", 0, "да"),
    ];
    dedupe_cross_channel(&mut backchannel, &[], &HashMap::new());
    assert_eq!(
        (backchannel.len(), backchannel[1].speaker.as_str()),
        (2, "Спикер A")
    );
}

#[test]
fn text_similarity_and_words_match_cases() {
    for (a, b, expected) in [
        ("вода", "вода", true),
        ("вода", "воде", true),
        ("дыня", "дымка", false),
        ("стол", "стон", false),
        ("work", "word", false),
    ] {
        assert_eq!(words_match(a, b), expected, "{a} vs {b}");
    }

    assert!(
        text_similarity(
            "Всё ещё альфа бета гамма дельта?",
            "Сегодня всё еще альфа бета гамма дельта и дальше."
        ) >= 0.85
    );
    assert!(
        text_similarity(
            "альфа бета гамма дельта эпсилон дзета",
            "альфа бета гамма дельты эпсилон дзета эта тета йота каппа лямбда"
        ) >= 0.85
    );
    assert!(text_similarity("воде", "вода") >= 0.55);
    assert!(text_similarity("дыня", "дымка") < 0.55);
    assert!(text_similarity("стол", "стон") < 0.55);
    assert!(text_similarity("да", "так да уменьшил") < 0.55);
}

#[test]
fn unmatched_and_tail_reconcile_rules() {
    let mut same_ch = vec![
        info("Участник 1", 0, vec![1.0, 0.0], 5, 10.0),
        info("Участник 2", 0, vec![1.0, 0.0], 5, 10.0),
    ];
    let mut same_utts = vec![
        utt(1.0, 3.0, "Участник 1", 0, "первая реплика"),
        utt(10.0, 12.0, "Участник 2", 0, "вторая реплика"),
    ];
    reconcile_channels(&mut same_ch, &mut same_utts);
    assert_eq!(same_ch.len(), 2);

    let mut matched = info("Я", 0, vec![1.0, 0.0], 5, 10.0);
    matched.matched = true;
    matched.matched_name = Some("Я".to_string());
    let mut tail = info("Участник 2", 0, vec![1.0, 0.0], 1, 2.0);
    tail.candidates.push(("Я".to_string(), 0.8));
    let mut merge_infos = vec![matched, tail];
    let mut merge_utts = vec![
        utt(1.0, 5.0, "Я", 0, "моя реплика"),
        utt(10.0, 11.0, "Участник 2", 0, "хвост"),
    ];
    reconcile_channels(&mut merge_infos, &mut merge_utts);
    assert_eq!((merge_infos.len(), merge_infos[0].name.as_str()), (1, "Я"));

    for channel in [0, 1] {
        let mut known = info("A", 0, vec![1.0, 0.0], 5, 10.0);
        known.matched = true;
        let unknown = info("B", channel, vec![1.0, 0.0], 1, 0.8);
        let mut infos = vec![known, unknown];
        let mut utterances = vec![
            utt(0.0, 3.0, "A", 0, "раз два"),
            utt(0.0, 0.8, "B", channel, "раз два"),
        ];
        reconcile_channels(&mut infos, &mut utterances);
        assert_eq!((infos.len(), utterances[1].speaker.as_str()), (2, "B"));
    }

    let mut known = info("A", 0, vec![1.0, 0.0], 5, 10.0);
    known.matched = true;
    let unknown = info("B", 1, vec![1.0, 0.0], 1, 0.8);
    let mut bridge = info("C", 1, vec![1.0, 0.0], 3, 4.0);
    bridge.candidates.push(("A".to_string(), 0.8));
    let mut bridge_infos = vec![known, unknown, bridge];
    let mut bridge_utts = vec![
        utt(0.0, 3.0, "A", 0, "раз два"),
        utt(0.0, 0.8, "B", 1, "раз два"),
        utt(0.0, 3.0, "C", 1, "раз два"),
    ];
    reconcile_channels(&mut bridge_infos, &mut bridge_utts);
    assert_ne!(bridge_utts[1].speaker, "A");
}

#[test]
fn cross_channel_reconcile_guards() {
    let mut no_overlap_infos = vec![
        info("Участник 1", 0, vec![1.0, 0.0], 1, 3.0),
        info("Собеседник 1", 1, vec![1.0, 0.0], 1, 3.0),
    ];
    let mut no_overlap_utts = vec![
        utt(1.0, 3.0, "Участник 1", 0, "первая реплика"),
        utt(20.0, 22.0, "Собеседник 1", 1, "вторая реплика"),
    ];
    reconcile_channels(&mut no_overlap_infos, &mut no_overlap_utts);
    assert_eq!(
        (
            no_overlap_infos.len(),
            no_overlap_utts[0].speaker.as_str(),
            no_overlap_utts[1].speaker.as_str()
        ),
        (2, "Участник 1", "Собеседник 1")
    );

    let mut weak_echo_infos = vec![
        info("Участник 5", 0, vec![1.0, 0.0], 1, 1.8),
        info("Собеседник 1", 1, vec![0.3, 0.95], 1, 3.0),
    ];
    let mut weak_echo_utts = vec![
        utt(10.0, 11.8, "Участник 5", 0, "Слово."),
        utt(9.8, 12.8, "Собеседник 1", 1, "Слово."),
    ];
    reconcile_channels(&mut weak_echo_infos, &mut weak_echo_utts);
    assert_eq!(
        (
            weak_echo_infos.len(),
            weak_echo_utts[0].speaker.as_str(),
            weak_echo_utts[1].speaker.as_str()
        ),
        (1, "Собеседник 1", "Собеседник 1")
    );

    let mut a = info("Спикер A", 0, vec![1.0, 0.0], 1, 5.0);
    a.matched = true;
    a.matched_name = Some("Спикер A".to_string());
    let mut b = info("Спикер B", 1, vec![1.0, 0.0], 1, 5.0);
    b.matched = true;
    b.matched_name = Some("Спикер B".to_string());
    let mut diff_matched = vec![a, b];
    let mut diff_matched_utts = vec![
        utt(1.0, 6.0, "Спикер A", 0, "одна и та же фраза"),
        utt(1.0, 6.0, "Спикер B", 1, "одна и та же фраза"),
    ];
    reconcile_channels(&mut diff_matched, &mut diff_matched_utts);
    assert_eq!(diff_matched.len(), 2);

    let mut diff_voices = vec![
        info("Я", 0, vec![1.0, 0.0], 1, 5.0),
        info("Собеседник 1", 1, vec![0.0, 1.0], 1, 5.0),
    ];
    let mut diff_utts = vec![
        utt(1.0, 6.0, "Я", 0, "сегодня хорошая погода"),
        utt(1.0, 6.0, "Собеседник 1", 1, "совсем другой разговор"),
    ];
    reconcile_channels(&mut diff_voices, &mut diff_utts);
    assert_eq!(diff_voices.len(), 2);

    let mut cand_a = info("Спикер A", 0, vec![1.0; mr_ml::EMBEDDING_DIM], 5, 10.0);
    cand_a.matched = true;
    cand_a.matched_name = Some("Спикер A".to_string());
    cand_a.candidates = vec![("Спикер A".to_string(), 0.70)];
    let mut cand_b = info("Спикер B", 0, vec![1.0; mr_ml::EMBEDDING_DIM], 3, 5.0);
    cand_b.candidates = vec![("Спикер B".to_string(), 0.55)];
    let mut cand_infos = vec![cand_a, cand_b];
    reconcile_channels(&mut cand_infos, &mut []);
    assert_eq!(cand_infos.len(), 2);

    // Два безымянных кластера ch1 (разные голоса) и общий эхо-кластер ch0:
    // DSU не должен склеивать обоих удалённых участников в одного через ch0.
    let mut trans_infos = vec![
        info("Собеседник 1", 1, vec![1.0, 0.0, 0.0], 5, 10.0),
        info("Собеседник 2", 1, vec![0.0, 1.0, 0.0], 5, 10.0),
        info("Участник 2", 0, vec![0.8, 0.6, 0.0], 2, 3.0),
    ];
    let mut trans_utts = vec![
        utt(0.0, 2.0, "Собеседник 1", 1, "первая фраза эхо"),
        utt(0.1, 2.0, "Участник 2", 0, "первая фраза эхо"),
        utt(5.0, 7.0, "Собеседник 2", 1, "вторая фраза эхо"),
        utt(5.1, 7.0, "Участник 2", 0, "вторая фраза эхо"),
    ];
    reconcile_channels(&mut trans_infos, &mut trans_utts);
    assert_eq!(trans_infos.len(), 2);
    assert_ne!(trans_utts[0].speaker, trans_utts[2].speaker);
    assert_eq!(trans_utts[1].speaker, "Собеседник 1");

    let mut short_remote_infos = vec![
        info("Я", 0, vec![1.0, 0.0], 10, 20.0),
        info("Собеседник 1", 1, vec![0.0, 1.0], 1, 2.0),
    ];
    let mut short_remote_utts = vec![
        utt(0.0, 2.0, "Я", 0, "короткая общая фраза"),
        utt(0.1, 2.0, "Собеседник 1", 1, "короткая общая фраза"),
    ];
    reconcile_channels(&mut short_remote_infos, &mut short_remote_utts);
    assert_eq!(
        (
            short_remote_infos.len(),
            short_remote_utts[0].speaker.as_str(),
            short_remote_utts[1].speaker.as_str()
        ),
        (2, "Я", "Собеседник 1")
    );
}

#[test]
fn merge_utterances_and_speaker_stats_rules() {
    let best_copy = merge_utterances(vec![
        utt(10.0, 20.0, "Собеседник 1", 0, "один два три четыре"),
        utt(10.2, 20.2, "Собеседник 1", 1, "один два три четыре пять"),
    ]);
    assert_eq!(
        (best_copy.len(), best_copy[0].text.as_str()),
        (1, "один два три четыре пять")
    );

    let pad_both = merge_utterances(vec![
        utt(10.0, 20.0, "Я", 0, "первая часть фразы"),
        utt(19.5, 21.0, "Я", 0, "вторая часть фразы"),
    ]);
    assert!(
        pad_both.len() == 1
            && pad_both[0].text.contains("первая")
            && pad_both[0].text.contains("вторая")
    );

    let pad_sub = merge_utterances(vec![
        utt(10.0, 20.0, "Я", 0, "начало длинной тестовой фразы"),
        utt(
            19.5,
            21.0,
            "Я",
            0,
            "начало длинной тестовой фразы продолжение",
        ),
    ]);
    assert_eq!(pad_sub[0].text, "начало длинной тестовой фразы продолжение");

    assert_eq!(
        merge_utterances(vec![
            utt(1.0, 2.0, "Я", 0, "ну в общем"),
            utt(2.1, 3.0, "Я", 0, "в общем")
        ])[0]
            .text,
        "ну в общем в общем"
    );
    let joined = merge_utterances(vec![
        utt(1.0, 2.0, "Я", 0, "первая фраза"),
        utt(2.4, 3.0, "Я", 0, "вторая фраза"),
    ]);
    assert!(
        joined.len() == 1 && joined[0].text.contains("первая") && joined[0].text.contains("вторая")
    );
    assert_eq!(
        merge_utterances(vec![
            utt(1.0, 2.0, "Я", 0, "да"),
            utt(2.2, 3.0, "Я", 0, "давай")
        ])[0]
            .text,
        "да давай"
    );

    let mut infos = vec![
        info("Я", 0, vec![1.0, 0.0], 9, 99.0),
        info("Пропавший", 0, vec![0.0, 1.0], 9, 99.0),
    ];
    refresh_speaker_stats(
        &mut infos,
        &[utt(1.0, 3.0, "Я", 0, "раз"), utt(3.5, 4.0, "Я", 0, "два")],
    );
    assert_eq!(
        (
            infos.len(),
            infos[0].utterances_count,
            infos[0].total_speech_sec
        ),
        (1, 2, 2.5)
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
fn split_words_by_bounds_edge_cases_and_punctuation() {
    let late = vec!["w"; 12];
    let late_out = split_words_by_bounds(&late, &[0.0, 1.0, 2.0, 3.0, 20.0]);
    assert_eq!(late_out.len(), 4);
    assert_eq!(
        late_out
            .iter()
            .map(|t| t.split_whitespace().count())
            .sum::<usize>(),
        12
    );

    assert_eq!(
        split_words_by_bounds(&["a", "b", "c", "d", "e"], &[0.0, 2.0, 4.0]).join(" "),
        "a b c d e"
    );
    let rem = split_words_by_bounds(&["a", "b", "c", "d"], &[0.0, 1.0, 4.0, 5.0]);
    assert_eq!(rem.len(), 3);
    assert!(rem.iter().all(|t| !t.is_empty()) && rem.join(" ") == "a b c d");
    assert_eq!(
        split_words_by_bounds(&["one"], &[0.0, 1.0, 2.0, 3.0]),
        vec!["one", "", ""]
    );

    let sentences = [
        "Первая",
        "фраза",
        "завершена.",
        "Вторая",
        "фраза",
        "началась",
    ];
    assert_eq!(
        split_words_by_bounds(&sentences, &[0.0, 2.8, 6.0]),
        vec!["Первая фраза завершена.", "Вторая фраза началась"]
    );
}

#[test]
fn profile_loader_skips_foreign_space_uses_prototypes_and_recomputes_centroid() {
    let dir = std::env::temp_dir().join(format!("mr-vp-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join("voiceprints.json");
    let emb = vec![0.1f64; mr_ml::EMBEDDING_DIM];

    std::fs::write(
        &file,
        serde_json::to_string(&serde_json::json!({
            "version": 3,
            "embedding_space": "another-space",
            "profiles": [{"name": "Чужой", "embedding": emb.clone()}],
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(read_profiles_file(&file).is_empty());

    std::fs::write(
        &file,
        serde_json::to_string(&serde_json::json!({
            "version": 3,
            "embedding_space": mr_ml::EMBEDDING_SPACE,
            "profiles": [{
                "name": "Свой",
                "prototypes": [{"id": "p1", "embedding": emb, "duration_sec": 4.0, "quality": 1.0, "created_at": "", "snippet_relpath": null}]
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    let proto = read_profiles_file(&file);
    assert_eq!(
        (proto.len(), proto[0].embedding.len()),
        (1, mr_ml::EMBEDDING_DIM)
    );

    let mut a = vec![0.0f64; mr_ml::EMBEDDING_DIM];
    a[0] = 1.0;
    let mut b = vec![0.0f64; mr_ml::EMBEDDING_DIM];
    b[1] = 1.0;
    std::fs::write(
        &file,
        serde_json::to_string(&serde_json::json!({
            "version": 3,
            "embedding_space": mr_ml::EMBEDDING_SPACE,
            "profiles": [{
                "name": "Свой",
                "embedding": a.clone(),
                "samples_count": 2,
                "prototypes": [
                    {"id": "p1", "embedding": a, "duration_sec": 4.0, "quality": 1.0, "created_at": ""},
                    {"id": "p2", "embedding": b, "duration_sec": 4.0, "quality": 1.0, "created_at": ""},
                ]
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    let drifted = read_profiles_file(&file);
    let _ = std::fs::remove_dir_all(&dir);
    let expected = mr_ml::weighted_centroid(&[vec![1.0, 0.0], vec![0.0, 1.0]], &[4.0, 4.0]);
    let flat: Vec<f64> = drifted[0].embedding[..2].to_vec();
    assert!(
        mr_ml::cosine_similarity(&flat, &expected) > 0.999 && (flat[0] - flat[1]).abs() < 1e-12
    );
}

#[test]
fn pauses_split_long_utterance_and_isolate_dialog_turns() {
    let samples = speech_with_pauses(12.0, &[(5.0, 5.33), (9.0, 9.33)]);
    let u = plain_utt(0.0, 12.0, "один два три четыре пять шесть семь восемь");
    let out = split_at_pauses(&samples, std::slice::from_ref(&u));
    assert!(out.len() >= 3 && out.iter().all(|s| s.end - s.start <= 6.01));
    assert_eq!(
        out.iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        u.text
    );
    // Тихая копия режется там же: порог паузы не зависит от громкости.
    let quiet: Vec<f32> = samples.iter().map(|x| x * 0.01).collect();
    assert_eq!(out.len(), split_at_pauses(&quiet, &[u]).len());

    let dialog = speech_with_pauses(6.0, &[(3.0, 3.22), (3.7, 3.92)]);
    let d_utt = plain_utt(
        0.0,
        6.0,
        "Вводная фраза первого спикера. Короткий ответ. Финальная фраза разговора.",
    );
    let d_out = split_at_pauses(&dialog, std::slice::from_ref(&d_utt));
    assert_eq!(d_out.len(), 3);
    assert!(d_out[1].text.contains("Короткий ответ"));
    assert_eq!(
        d_out
            .iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        d_utt.text
    );
}

#[test]
fn pause_discrimination_distinguishes_closures_from_dialog_turns() {
    let micro = speech_with_pauses(4.5, &[(1.0, 1.04), (2.5, 2.54)]);
    let u_micro = plain_utt(
        0.0,
        4.5,
        "Непрерывный поток слов без настоящих пауз в диалоге",
    );
    assert_eq!(split_at_pauses(&micro, &[u_micro]).len(), 1);

    let closure = speech_with_pauses(4.0, &[(2.0, 2.09)]);
    assert_eq!(
        split_at_pauses(
            &closure,
            &[plain_utt(0.0, 4.0, "Фраза со смычкой внутри слова")]
        )
        .len(),
        1
    );

    let turn = speech_with_pauses(4.0, &[(2.0, 2.15)]);
    assert_eq!(
        split_at_pauses(
            &turn,
            &[plain_utt(
                0.0,
                4.0,
                "Первая реплика диалога. Ответная реплика собеседника."
            )]
        )
        .len(),
        2
    );

    let long_pauses: Vec<(f64, f64)> = (1..20).map(|s| (s as f64, s as f64 + 0.22)).collect();
    let long_samples = speech_with_pauses(20.0, &long_pauses);
    let long_text = (1..=40)
        .map(|i| format!("слово{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let long_out = split_at_pauses(&long_samples, &[plain_utt(0.0, 20.0, &long_text)]);
    assert!(long_out.len() >= 15 && long_out.iter().all(|s| s.end - s.start <= 6.6));
    assert_eq!(
        (
            long_out.first().unwrap().start,
            long_out.last().unwrap().end
        ),
        (0.0, 20.0)
    );
}

#[test]
fn split_at_pauses_handles_mostly_silent_and_quiet_speaker_channels() {
    let mut sparse = vec![0.0f32; 16_000 * 40];
    fill_tone(&mut sparse, 10.0, 11.8, 0.2);
    fill_tone(&mut sparse, 12.2, 14.0, 0.2);
    let split = split_at_pauses(
        &sparse,
        &[utt(10.0, 14.0, "Собеседник 1", 1, "первая вторая")],
    );
    assert_eq!(split.len(), 2, "{split:?}");
    assert!((split[0].end - 12.0).abs() < 0.35);

    let mut dense = vec![0.0f32; 16_000 * 35];
    fill_tone(&mut dense, 0.5, 1.0, 0.2);
    fill_tone(&mut dense, 1.35, 5.5, 0.2);
    fill_tone(&mut dense, 6.0, 20.0, 0.2);
    fill_tone(&mut dense, 24.5, 25.2, 0.2 * 0.125);
    fill_tone(&mut dense, 25.45, 28.5, 0.2 * 0.125);
    let dense_split = split_at_pauses(
        &dense,
        &[
            utt(0.5, 5.5, "Собеседник 1", 1, "громкая реплика"),
            utt(24.5, 28.5, "Собеседник 2", 1, "тихая реплика"),
        ],
    );
    assert_eq!(dense_split.iter().filter(|u| u.start < 6.0).count(), 1);
    assert_eq!(dense_split.iter().filter(|u| u.start >= 24.0).count(), 1);
}

#[test]
fn tiny_quiet_utterance_does_not_switch_channel_min_unit() {
    let mut samples = vec![0.0f32; 16_000 * 35];
    fill_tone(&mut samples, 0.5, 1.0, 0.2);
    fill_tone(&mut samples, 1.35, 5.5, 0.2);
    fill_tone(&mut samples, 6.0, 20.0, 0.2);
    fill_tone(&mut samples, 24.5, 25.2, 0.2 * 0.125);
    let split = split_at_pauses(
        &samples,
        &[
            utt(0.5, 5.5, "Собеседник 1", 1, "громкая реплика"),
            utt(6.0, 20.0, "Собеседник 1", 1, "фоновая речь"),
            utt(24.5, 25.2, "Собеседник 2", 1, "короткий ответ"),
        ],
    );
    assert_eq!(split.iter().filter(|u| u.start < 6.0).count(), 2);
    assert_eq!(split.iter().filter(|u| u.start >= 24.0).count(), 1);
}

#[test]
fn pick_samples_prefers_separated_voice_and_never_overhangs_short_turns() {
    let mut good = utt(10.0, 14.0, "A", 0, "чистая обособленная реплика");
    good.silhouette = 0.9;
    let mut noisy = utt(1.0, 5.0, "A", 0, "чистая обособленная реплика");
    noisy.silhouette = -0.5;
    assert_eq!(pick_samples(&[&noisy, &good], 1)[0].start, 10.0);

    let mut crumb = utt(1.0, 1.35, "A", 0, "да");
    crumb.silhouette = 1.0;
    let mut extractable = utt(5.0, 5.45, "A", 0, "хорошо");
    extractable.silhouette = -0.4;
    let bounded = utt(10.0, 13.96, "A", 0, "чистая обособленная реплика");
    let tiny = utt(10.006, 10.306, "A", 0, "угу");
    let micro = utt(12.0, 12.05, "A", 0, "а");
    for u in [&crumb, &extractable, &bounded, &tiny, &micro] {
        let s = &pick_samples(&[u], 1)[0];
        assert!(s.start >= u.start && s.end <= u.end && s.dur <= u.end - u.start + 1e-9);
    }
    let ranked = pick_samples(&[&crumb, &extractable], 2);
    assert_eq!((ranked[0].start, ranked[1].start), (5.0, 1.0));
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
fn speaker_change_cuts_snaps_to_quiet_frames_and_pauses() {
    let a = vec![1.0, 0.0];
    let b = vec![0.0, 1.0];
    let quiet_win = [0.0, 0.5, 1.0, 1.5, 2.0]
        .into_iter()
        .map(|t| (t, if t < 2.0 { a.clone() } else { b.clone() }))
        .collect::<Vec<_>>();
    let mut quiet_samples = vec![0.2f32; 16000 * 5];
    quiet_samples[16000 * 19 / 10..16000 * 21 / 10].fill(0.0);
    let quiet_cuts = speaker_change_cuts(&quiet_samples, 0.0, 5.0, &quiet_win, &[]);
    assert!(quiet_cuts.len() == 1 && (1.9..=2.1).contains(&quiet_cuts[0]));

    let wins = vec![
        (0.0, a.clone()),
        (1.0, a),
        (2.0, vec![1.0, 0.0]),
        (3.0, b.clone()),
        (4.0, b),
    ];
    let word_list = words(&[
        ("первый", 0.5, 1.9),
        ("второй", 3.2, 3.3),
        ("третий", 3.4, 4.5),
    ]);
    // Длинная пауза 1.3 с дальше от середины 3.3, но перевешивает короткую 0.1 с.
    assert_eq!(
        speaker_change_cuts(&vec![0.0f32; 16000 * 5], 0.0, 5.0, &wins, &word_list),
        vec![2.55]
    );

    let mut loud_gap = vec![0.0f32; 16000 * 5];
    loud_gap[16000 * 2525 / 1000..16000 * 2575 / 1000].fill(0.5);
    // Тишина важнее длительности: короткая тихая пауза у 3.35 выигрывает у громкой длинной 2.55.
    assert_eq!(
        speaker_change_cuts(&loud_gap, 0.0, 5.0, &wins, &word_list),
        vec![3.35]
    );

    let mix = vec![std::f64::consts::FRAC_1_SQRT_2; 2];
    let stride_wins = vec![
        (0.0, vec![1.0, 0.0]),
        (1.0, mix),
        (2.0, vec![0.0, 1.0]),
        (3.0, vec![0.0, 1.0]),
    ];
    let mut stride_samples = vec![0.2f32; 16000 * 5];
    stride_samples[16000 * 25 / 10..16000 * 27 / 10].fill(0.0);
    let stride_cuts = speaker_change_cuts(&stride_samples, 0.0, 5.0, &stride_wins, &[]);
    assert!(stride_cuts.len() == 1 && (2.5..=2.7).contains(&stride_cuts[0]));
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

#[test]
fn split_utterance_and_word_pauses_preserve_ctc_word_timestamps() {
    let mut u = plain_utt(0.0, 5.0, "слово1 слово2 слово3 слово4");
    u.words = words(&[
        ("слово1", 0.2, 0.6),
        ("слово2", 0.8, 1.2),
        ("слово3", 3.2, 3.6),
        ("слово4", 3.8, 4.2),
    ]);
    u.ctc_used = true;
    let parts = split_utterance_by_bounds(&u, &[0.0, 2.0, 5.0]);
    assert_eq!(
        (parts.len(), parts[0].text.as_str(), parts[1].text.as_str()),
        (2, "слово1 слово2", "слово3 слово4")
    );
    assert_eq!((parts[0].words.len(), parts[1].words.len()), (2, 2));

    let mut wp = plain_utt(0.0, 8.0, "слово1 слово2 слово3 слово4");
    wp.channel = Some(0);
    wp.words = words(&[
        ("слово1", 0.5, 1.5),
        ("слово2", 1.6, 2.5),
        ("слово3", 3.6, 5.0),
        ("слово4", 5.2, 6.5),
    ]);
    wp.ctc_used = true;
    let out = split_by_word_pauses(&[wp], 0.8);
    assert_eq!(
        (out.len(), out[0].text.as_str(), out[1].text.as_str()),
        (2, "слово1 слово2", "слово3 слово4")
    );
    assert!((out[0].end - 3.05).abs() < 0.02 && (out[1].start - 3.05).abs() < 0.02);
}

#[test]
fn local_and_split_window_regions_respect_echo_masks() {
    let mixed = echo_evidence(
        4.0,
        &[
            (0.0, 2.0, FrameClass::EchoOnly),
            (2.0, 4.0, FrameClass::LocalOnly),
        ],
    );
    let (start, end) = local_region(&mixed, 0.0, 4.0, MIN_LOCAL_EMBED_SEC).expect("локальная речь");
    assert!((start - 2.0).abs() < 0.05 && (end - 4.0).abs() < 0.05);
    assert!(local_region(
        &echo_evidence(4.0, &[(0.0, 4.0, FrameClass::EchoOnly)]),
        0.0,
        4.0,
        MIN_LOCAL_EMBED_SEC
    )
    .is_none());
    assert!(local_region(
        &echo_evidence(
            2.2,
            &[
                (0.0, 1.7, FrameClass::EchoOnly),
                (1.7, 2.2, FrameClass::LocalOnly)
            ]
        ),
        0.0,
        2.2,
        MIN_LOCAL_EMBED_SEC
    )
    .is_none());

    let ev = echo_evidence(
        3.0,
        &[
            (0.0, 1.0, FrameClass::LocalOnly),
            (1.0, 3.0, FrameClass::EchoOnly),
        ],
    );
    let (ws, we) = split_window_region(Some(&ev), 0.0, 1.6).expect("локальная половина окна");
    assert!(ws < 0.05 && (we - 1.0).abs() < 0.05);
    assert!(split_window_region(Some(&ev), 1.0, 2.6).is_none());
    assert_eq!(split_window_region(None, 0.0, 1.6), Some((0.0, 1.6)));
}

#[test]
fn short_cluster_is_candidate_for_profile_match() {
    let label_of = HashMap::from([(0, 0), (1, 0), (2, 1), (3, 1)]);
    let embs = vec![
        Some(vec![1.0, 0.0]),
        Some(vec![1.0, 0.0]),
        Some(vec![0.0, 1.0]),
        None,
    ];
    let eligible = eligible_clusters(&[0, 1], &label_of, &embs, &[1.5, 1.5, 1.0, 4.0]);
    assert_eq!(
        eligible.iter().map(|&(i, _)| i).collect::<Vec<_>>(),
        vec![0, 1]
    );
    assert!((eligible[0].1 - 3.0).abs() < 1e-9 && (eligible[1].1 - 1.0).abs() < 1e-9);
    assert_eq!(
        eligible_clusters(&[0, 1], &label_of, &embs, &[1.5, 1.5, 2.4, 4.0]).len(),
        2
    );
}

#[test]
fn reassign_short_replies_checks_neighbor_consistency() {
    let utterances = vec![
        utt(0.0, 2.0, "A", 0, "нейтральная тестовая фраза"),
        utt(2.2, 2.7, "A", 0, "да"),
        utt(2.9, 5.0, "A", 0, "нейтральная тестовая фраза"),
        utt(10.0, 12.0, "A", 0, "нейтральная тестовая фраза"),
    ];
    let quals = [1.0; 4];

    let mut weak_labels = HashMap::from([(0, 0), (1, 1), (2, 0), (3, 1)]);
    reassign_short_replies(
        &utterances,
        &[
            Some(vec![1.0, 0.0]),
            Some(vec![1.0, 0.0]),
            Some(vec![1.0, 0.0]),
            Some(vec![-1.0, 0.0]),
        ],
        &[2.0, 0.5, 2.1, 2.0],
        &quals,
        &mut weak_labels,
    );
    assert_eq!(weak_labels[&1], 0);

    let mut conf_labels = HashMap::from([(0, 0), (1, 1), (2, 0)]);
    reassign_short_replies(
        &utterances[..3],
        &[
            Some(vec![0.0, 1.0]),
            Some(vec![1.0, 0.0]),
            Some(vec![0.0, 1.0]),
        ],
        &[2.0, 0.5, 2.1],
        &[1.0; 3],
        &mut conf_labels,
    );
    assert_eq!(conf_labels[&1], 1);

    let mut diff_labels = HashMap::from([(0, 0), (1, 2), (2, 1), (3, 2)]);
    reassign_short_replies(
        &utterances,
        &[
            Some(vec![1.0, 0.0]),
            Some(vec![1.0, 0.0]),
            Some(vec![0.0, 1.0]),
            Some(vec![0.0, -1.0]),
        ],
        &[2.0, 0.5, 2.1, 2.0],
        &quals,
        &mut diff_labels,
    );
    assert_eq!(diff_labels[&1], 2);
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
fn ch1_refinement_splits_pause_and_lexical_boundaries() {
    let mut pause_u = utt(
        0.0,
        8.0,
        "Собеседник 1",
        1,
        "альфа бета гамма дельта эпсилон дзета",
    );
    pause_u.words = words(&[
        ("альфа", 0.2, 1.2),
        ("бета", 1.3, 2.5),
        ("гамма", 2.6, 3.9),
        ("дельта", 4.15, 5.2),
        ("эпсилон", 5.3, 6.5),
        ("дзета", 6.6, 7.8),
    ]);
    pause_u.ctc_used = true;
    let mut pause_utts = vec![pause_u];
    refine_ch1_utterances(
        &mut pause_utts,
        &[
            utt(0.0, 3.9, "Собеседник 1", 1, ""),
            utt(4.2, 8.0, "Собеседник 2", 1, ""),
        ],
        &HashMap::new(),
        &HashMap::new(),
    );
    assert_eq!(
        (
            pause_utts.len(),
            pause_utts[0].speaker.as_str(),
            pause_utts[1].speaker.as_str()
        ),
        (2, "Собеседник 1", "Собеседник 2")
    );
    assert!((pause_utts[0].end - 4.03).abs() < 0.02 && pause_utts[1].start == pause_utts[0].end);

    let mut lex_u = utt(
        0.0,
        7.5,
        "Собеседник 1",
        1,
        "альфа бета гамма. — дельта эпсилон",
    );
    lex_u.words = words(&[
        ("альфа", 0.3, 1.1),
        ("бета", 1.2, 2.0),
        ("гамма.", 2.1, 3.2),
        ("—", 0.0, 0.0),
        ("дельта", 3.3, 5.0),
        ("эпсилон", 5.1, 7.2),
    ]);
    lex_u.ctc_used = true;
    let mut lex_utts = vec![lex_u];
    refine_ch1_utterances(
        &mut lex_utts,
        &[
            utt(0.0, 3.1, "Собеседник 1", 1, ""),
            utt(3.4, 7.5, "Собеседник 2", 1, ""),
        ],
        &HashMap::new(),
        &HashMap::new(),
    );
    assert_eq!(
        (
            lex_utts.len(),
            lex_utts[0].text.as_str(),
            lex_utts[1].text.as_str()
        ),
        (2, "альфа бета гамма.", "— дельта эпсилон")
    );
    assert_eq!(
        (lex_utts[0].speaker.as_str(), lex_utts[1].speaker.as_str()),
        ("Собеседник 1", "Собеседник 2")
    );
}

#[test]
fn ch1_refinement_skips_short_unaligned_and_checks_interior_and_dash_clamping() {
    let mut short = utt(0.0, 5.9, "Собеседник 1", 1, "альфа бета. гамма дельта");
    short.words = words(&[
        ("альфа", 0.2, 1.2),
        ("бета.", 1.3, 2.8),
        ("гамма", 3.0, 4.2),
        ("дельта", 4.3, 5.8),
    ]);
    let mut unaligned = utt(
        10.0,
        17.0,
        "Собеседник 1",
        1,
        "альфа бета гамма дельта эпсилон дзета",
    );
    unaligned.words = words(&[
        ("альфа", 10.2, 11.2),
        ("бета", 11.24, 12.4),
        ("гамма", 12.44, 13.5),
        ("дельта", 13.54, 14.6),
        ("эпсилон", 14.64, 15.8),
        ("дзета", 15.84, 16.8),
    ]);
    let mut near_edge = utt(20.0, 27.0, "Собеседник 1", 1, "альфа бета. гамма дельта");
    near_edge.words = words(&[
        ("альфа", 20.2, 23.0),
        ("бета.", 23.1, 26.05),
        ("гамма", 26.25, 26.6),
        ("дельта", 26.65, 26.9),
    ]);
    let mut skipped = vec![short, unaligned, near_edge];
    refine_ch1_utterances(
        &mut skipped,
        &[
            utt(2.9, 5.9, "Собеседник 2", 1, ""),
            utt(13.5, 17.0, "Собеседник 2", 1, ""),
            utt(26.1, 27.0, "Собеседник 2", 1, ""),
        ],
        &HashMap::new(),
        &HashMap::new(),
    );
    assert_eq!(skipped.len(), 3);

    let interior_timeline = vec![
        utt(0.0, 2.9, "Собеседник 1", 1, ""),
        utt(3.05, 5.7, "Собеседник 2", 1, ""),
        utt(5.8, 9.0, "Собеседник 1", 1, ""),
    ];
    let mut aligned = vec![{
        let mut u = utt(
            0.0,
            9.0,
            "Собеседник 1",
            1,
            "альфа бета. гамма дельта? эпсилон дзета",
        );
        u.words = words(&[
            ("альфа", 0.2, 1.4),
            ("бета.", 1.5, 2.9),
            ("гамма", 3.1, 4.3),
            ("дельта?", 4.4, 5.6),
            ("эпсилон", 5.8, 7.2),
            ("дзета", 7.3, 8.8),
        ]);
        u
    }];
    refine_ch1_utterances(
        &mut aligned,
        &interior_timeline,
        &HashMap::new(),
        &HashMap::new(),
    );
    assert_eq!(
        (
            aligned.len(),
            aligned[1].speaker.as_str(),
            aligned[1].text.as_str()
        ),
        (3, "Собеседник 2", "гамма дельта?")
    );

    let mut unaligned_end = vec![{
        let mut u = utt(
            0.0,
            9.0,
            "Собеседник 1",
            1,
            "альфа бета. гамма дельта эпсилон дзета",
        );
        u.words = words(&[
            ("альфа", 0.2, 1.4),
            ("бета.", 1.5, 2.9),
            ("гамма", 3.1, 4.3),
            ("дельта", 4.4, 5.6),
            ("эпсилон", 5.64, 7.2),
            ("дзета", 7.25, 8.8),
        ]);
        u
    }];
    refine_ch1_utterances(
        &mut unaligned_end,
        &interior_timeline,
        &HashMap::new(),
        &HashMap::new(),
    );
    assert_eq!(unaligned_end.len(), 1);

    let mut dash_u = utt(0.0, 8.5, "Собеседник 1", 1, "альфа бета. — гамма дельта");
    dash_u.words = words(&[
        ("альфа", 0.2, 1.0),
        ("бета.", 1.1, 2.0),
        ("—", 0.0, 0.0),
        ("гамма", 4.0, 6.0),
        ("дельта", 6.1, 8.2),
    ]);
    dash_u.ctc_used = true;
    let mut dash_utts = vec![dash_u];
    refine_ch1_utterances(
        &mut dash_utts,
        &[
            utt(0.0, 2.0, "Собеседник 1", 1, ""),
            utt(3.2, 8.5, "Собеседник 2", 1, ""),
        ],
        &HashMap::new(),
        &HashMap::new(),
    );
    let dash = &dash_utts[1].words[0];
    assert!(
        dash_utts.len() == 2
            && dash.w == "—"
            && dash.start_sec >= dash_utts[1].start
            && dash.end_sec <= dash_utts[1].end
    );
}

#[test]
fn ch1_refinement_verifier_rejects_unconfirmed_split_and_allows_confirmed() {
    let mut base = utt(0.0, 6.5, "Собеседник 1", 1, "альфа бета гамма. дельта");
    base.words = words(&[
        ("альфа", 0.2, 1.5),
        ("бета", 1.6, 3.0),
        ("гамма.", 3.1, 5.0),
        ("дельта", 5.4, 6.4),
    ]);
    let voice_timeline = vec![
        utt(0.0, 5.2, "Собеседник 1", 1, ""),
        utt(5.3, 6.5, "Собеседник 2", 1, ""),
    ];

    let mut rejected = vec![base.clone()];
    refine_ch1_with_verifier(
        &mut rejected,
        &voice_timeline,
        &HashMap::new(),
        &HashMap::new(),
        &mut |_, _, _, _| false,
    );
    assert_eq!(
        (rejected.len(), rejected[0].speaker.as_str()),
        (1, "Собеседник 1")
    );

    let mut confirmed = vec![base];
    refine_ch1_with_verifier(
        &mut confirmed,
        &voice_timeline,
        &HashMap::new(),
        &HashMap::new(),
        &mut |_, _, _, _| true,
    );
    assert_eq!(
        (
            confirmed.len(),
            confirmed[0].speaker.as_str(),
            confirmed[1].speaker.as_str()
        ),
        (2, "Собеседник 1", "Собеседник 2")
    );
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
