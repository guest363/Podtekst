use super::*;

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
