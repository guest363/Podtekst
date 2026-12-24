use super::*;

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
