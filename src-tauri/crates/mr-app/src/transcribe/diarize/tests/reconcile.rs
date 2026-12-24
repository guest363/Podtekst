use super::*;

fn info(name: &str, ch: i32, emb: Vec<f64>, count: usize, sec: f64) -> SpeakerInfo {
    let mut s = speaker_info(name, Some(ch), false, Some(emb));
    s.similarity = 0.0;
    s.silhouette = 0.0;
    s.utterances_count = count;
    s.total_speech_sec = sec;
    s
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
