use std::borrow::Cow;
use std::cell::RefCell;

use crate::TranscribeOptions;

use mr_ml::dictionary::Dictionary;

use super::engines::clean_whisper_text;
use super::far_field::{
    is_gigaam_quiet_latin_hallucination, needs_far_field_rescue, substantive_word_count,
};
use super::finish::{apply_dictionary, normalize_and_log_loop, report_progress, ChannelSink};
use super::run::{
    parse_bool_flag, rnnt_infer_error, whisper_hotword_prompt, whisper_infer_error,
    whisper_prompt_for,
};
use super::segment::{normalize_asr_chunk, SegmentPrep};

#[test]
fn dictionary_is_skipped_after_ctc_and_applied_otherwise() {
    let dictionary = Dictionary::new(&["мерши => merge".to_string()]);
    let mut text = "мерши".to_string();
    assert_eq!(apply_dictionary(&dictionary, true, &mut text), 0);
    assert_eq!(text, "мерши");
    assert_eq!(apply_dictionary(&dictionary, false, &mut text), 1);
    assert_eq!(text, "merge");
}

#[test]
fn normalize_lifts_quiet_speech_past_transient_click() {
    let mut samples = vec![0.0f32; 32_000];
    for (i, sample) in samples.iter_mut().enumerate() {
        *sample = 0.015 * (std::f32::consts::TAU * 440.0 * i as f32 / 16_000.0).sin();
    }
    samples[100] = 0.5;
    let (chunk, _) = normalize_asr_chunk(&samples);
    let speech_rms = (chunk[16_000..].iter().map(|x| x * x).sum::<f32>() / 16_000.0f32).sqrt();
    assert!(speech_rms >= 0.08, "speech_rms={speech_rms}");
    assert!(chunk.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
}

#[test]
fn whisper_hotword_prompt_keeps_canonical_terms_once() {
    let prompt = whisper_hotword_prompt(&[
        "гк => ГПК РФ".to_string(),
        "СК РФ".to_string(),
        "ск => СК РФ".to_string(),
    ]);
    assert_eq!(prompt.as_deref(), Some("ГПК РФ, СК РФ."));
    assert_eq!(whisper_hotword_prompt(&[]), None);
}

#[test]
fn whisper_prompt_for_adds_ruen_hint_only_for_ru_and_auto() {
    let ru_default = whisper_prompt_for(&[], "ru", true).unwrap();
    assert!(ru_default.contains("GitHub"));
    assert!(whisper_prompt_for(&[], "auto", true).is_some());
    assert_eq!(whisper_prompt_for(&[], "en", true), None);
    assert_eq!(whisper_prompt_for(&[], "ru", false), None);

    let with_terms = whisper_prompt_for(&["FastAPI".to_string()], "ru", true).unwrap();
    assert!(with_terms.contains("GitHub") && with_terms.ends_with("FastAPI."));
}

#[test]
fn clean_whisper_text_collapses_repeats_and_drops_exact_hallucinations() {
    assert_eq!(clean_whisper_text("Продолжение следует..."), "");
    assert_eq!(clean_whisper_text("Спасибо за просмотр!"), "");
    assert_eq!(
        clean_whisper_text("В конце видео скажем спасибо за просмотр и закроем задачу."),
        "В конце видео скажем спасибо за просмотр и закроем задачу."
    );
    assert_eq!(
        clean_whisper_text("Обновим конфиг. Обновим конфиг. Обновим конфиг."),
        "Обновим конфиг."
    );
    assert_eq!(
        clean_whisper_text("Спасибо за просмотр. Спасибо за просмотр. Спасибо за просмотр."),
        ""
    );
    assert_eq!(clean_whisper_text("Да. Да."), "Да. Да.");
}

#[test]
fn gigaam_v4_quiet_latin_hallucination_guard_preserves_real_speech() {
    for (v4, lang, rms, ctc, conf, text, expected) in [
        (true, "auto", 0.001, false, 0.0, "Okay.", true),
        (true, "auto", 0.002, true, 0.40, "Okay.", true),
        (true, "auto", 0.0075, true, 0.565, "Okay.", true),
        (true, "auto", 0.030, true, 0.493, "Yeah.", true),
        (true, "ru", 0.019, true, 0.681, "Mm-hmm.", true),
        (true, "en", 0.019, true, 0.681, "Mm-hmm.", false),
        (true, "auto", 0.011, true, 0.910, "Ohh.", true),
        (true, "auto", 0.019, true, 0.681, "Oh.", true),
        (true, "auto", 0.019, true, 0.681, "Ahh.", true),
        (true, "en", 0.019, true, 0.681, "Ohh.", false),
        (true, "auto", 0.019, true, 0.681, "Oh тест", false),
        (true, "auto", 0.002, true, 0.75, "Okay.", false),
        (true, "auto", 0.01, false, 0.0, "Okay.", false),
        (true, "auto", 0.030, true, 0.918, "No.", false),
        (true, "auto", 0.001, false, 0.0, "Да.", false),
        (false, "auto", 0.001, false, 0.0, "Okay.", false),
        (true, "auto", 0.001, false, 0.0, "Okay тест", false),
        (true, "auto", 0.011, true, 0.0, "sample text phrase.", true),
        (
            true,
            "auto",
            0.011,
            true,
            0.85,
            "sample text phrase.",
            false,
        ),
        (true, "en", 0.011, true, 0.0, "sample text phrase.", false),
        (
            true,
            "auto",
            0.030,
            false,
            0.0,
            "sample text phrase.",
            false,
        ),
    ] {
        assert_eq!(
            is_gigaam_quiet_latin_hallucination(v4, lang, rms, ctc, conf, text),
            expected,
            "v4={v4} lang={lang} rms={rms} ctc={ctc} conf={conf} text={text}"
        );
    }
}

#[test]
fn needs_far_field_rescue_only_on_collapsed_vad_speech() {
    assert!(!needs_far_field_rescue(false, 0.01, 10.0, 8.0, "", false));
    assert!(!needs_far_field_rescue(true, 0.001, 10.0, 8.0, "", false));
    assert!(!needs_far_field_rescue(true, 0.01, 2.0, 1.0, "", false));
    assert!(!needs_far_field_rescue(
        true,
        0.01,
        10.0,
        7.0,
        "раз два три четыре пять шесть семь восемь девять десять",
        false
    ));
    assert!(needs_far_field_rescue(true, 0.01, 3.0, 2.0, "", false));
    assert!(needs_far_field_rescue(
        true,
        0.01,
        10.0,
        3.0,
        "два слова",
        false
    ));
    assert!(needs_far_field_rescue(
        true,
        0.01,
        4.0,
        2.0,
        "слово слово слово слово слово",
        true
    ));
    assert_eq!(substantive_word_count("т а 1 раз два"), 2);
}

#[test]
fn normalize_keeps_quiet_noise_floor_unamplified() {
    let noise = vec![5e-5f32; 16_000];
    let (chunk, rms) = normalize_asr_chunk(&noise);
    assert!(matches!(chunk, Cow::Borrowed(_)));
    assert!((rms - 5e-5).abs() < 1e-6);
}

#[test]
fn bool_flag_parses_valid_tokens_and_rejects_unknown() {
    for raw in ["1", "true", "TRUE", " on ", "On"] {
        assert_eq!(parse_bool_flag(raw), Some(true), "{raw}");
    }
    for raw in ["0", "false", "FALSE", " off ", "Off"] {
        assert_eq!(parse_bool_flag(raw), Some(false), "{raw}");
    }
    for raw in ["", "  ", "yes", "no", "2", "maybe"] {
        assert_eq!(parse_bool_flag(raw), None, "{raw}");
    }
}

#[test]
fn normalize_stage_collapses_text_and_flags_loop() {
    let raw = [0.0f32; 8];
    let prep = SegmentPrep {
        seg_index: 4,
        ch: 1,
        label: "спикер",
        a: 1.0,
        b: 2.0,
        raw_chunk: &raw,
        chunk_buf: Cow::Borrowed(&raw),
        rms_raw: 0.01,
        rms: 0.01,
        vad_speech_sec: 0.0,
        mel: None,
        mel_frames: 0,
        gigaam_is_v4: true,
        blank_penalty: 0.0,
    };
    let (text, looped) = normalize_and_log_loop(&prep, "  раз   два   три ".to_string());
    assert_eq!(text, "раз два три");
    assert!(!looped);
    let (text, looped) = normalize_and_log_loop(&prep, "а а а а а а а а а а".to_string());
    assert_eq!(text, "а а а а а а а а а а");
    assert!(looped);
    let (text, looped) = normalize_and_log_loop(&prep, "   ".to_string());
    assert!(text.is_empty());
    assert!(!looped);
}

#[test]
fn progress_counts_done_segments_and_emits_event() {
    let events = RefCell::new(Vec::<(u8, String)>::new());
    let on_event = |pct: u8, message: &str| events.borrow_mut().push((pct, message.to_string()));
    let mut seg_index = 0usize;
    let mut done_segs = 0usize;
    let mut ctc_used_any = false;
    let mut dictionary_utts = 0usize;
    let mut dictionary_words = 0usize;
    let opts = TranscribeOptions::default();
    let dictionary = Dictionary::new(&[]);
    let mut sink = ChannelSink {
        utts: vec![],
        opts: &opts,
        dictionary: &dictionary,
        use_gigaam: true,
        total_segs: 2,
        seg_index: &mut seg_index,
        done_segs: &mut done_segs,
        ctc_used_any: &mut ctc_used_any,
        dictionary_utts: &mut dictionary_utts,
        dictionary_words: &mut dictionary_words,
        on_event: &on_event,
    };
    let (tokens, blank_ratio) = report_progress(&mut sink, None);
    assert_eq!(tokens, 0);
    assert_eq!(blank_ratio, 0.0);
    assert_eq!(*sink.done_segs, 1);
    assert_eq!(
        *events.borrow(),
        vec![(47, "Реплик распознано: 1 из 2".to_string())]
    );
    report_progress(&mut sink, None);
    assert_eq!(
        *events.borrow(),
        vec![
            (47, "Реплик распознано: 1 из 2".to_string()),
            (80, "Реплик распознано: 2 из 2".to_string()),
        ]
    );
}

#[test]
fn infer_error_messages_prefix_model_names() {
    assert_eq!(rnnt_infer_error(5, 128, "сбой"), "GigaAM: сбой");
    assert_eq!(whisper_infer_error(6, 256, "сбой"), "Whisper: сбой");
}
