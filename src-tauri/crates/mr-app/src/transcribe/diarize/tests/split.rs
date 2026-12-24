use super::*;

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
