use super::*;
use recording::{recording_name, RecordingState};

#[test]
fn cli_validates_speaker_bounds_and_ctc_options() {
    for args in [
        vec![
            "podtekst",
            "--transcribe",
            "a.wav",
            "--min-speakers",
            "2",
            "--max-speakers",
            "2",
        ],
        vec![
            "podtekst",
            "--transcribe",
            "a.wav",
            "--min-speakers",
            "2",
            "--max-speakers",
            "5",
        ],
        vec!["podtekst", "--transcribe", "a.wav", "--min-speakers", "3"],
    ] {
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(cli.validate_speakers().is_ok());
    }
    let bad = Cli::try_parse_from([
        "podtekst",
        "--transcribe",
        "a.wav",
        "--min-speakers",
        "5",
        "--max-speakers",
        "2",
    ])
    .unwrap();
    let err = bad.validate_speakers().unwrap_err();
    assert!(
        err.contains("--min-speakers") && err.contains("--max-speakers"),
        "{err}"
    );

    // Разбор флага не зависит от onnx: значения енума и значение по умолчанию.
    let ctc_off =
        Cli::try_parse_from(["podtekst", "--transcribe", "a.wav", "--ctc", "off"]).unwrap();
    assert_eq!(ctc_off.ctc, CtcMode::Off);
    let default_ctc = Cli::try_parse_from(["podtekst", "--transcribe", "a.wav"]).unwrap();
    assert_eq!(default_ctc.ctc, CtcMode::Auto);
}

#[cfg(feature = "onnx")]
#[test]
fn cli_transcribe_options_and_ctc_mode() {
    assert!(CtcMode::Auto.allows(true) && !CtcMode::Auto.allows(false));
    assert!(!CtcMode::Off.allows(true) && CtcMode::On.allows(false));

    let opts_off = Cli::try_parse_from([
        "podtekst",
        "--transcribe",
        "a.wav",
        "--engine",
        "gigaam",
        "--language",
        "RU",
        "--ctc",
        "off",
    ])
    .unwrap()
    .transcribe_options();
    assert!(!opts_off.ctc_enabled);
    assert_eq!(
        (opts_off.engine.as_str(), opts_off.language.as_str()),
        ("gigaam", "ru")
    );

    let opts_on = Cli::try_parse_from(["podtekst", "--transcribe", "a.wav", "--ctc", "on"])
        .unwrap()
        .transcribe_options();
    assert!(opts_on.ctc_enabled);
}

#[test]
fn recording_name_has_interval_and_date() {
    let start = 1_700_000_000u64;
    let name = recording_name(start, Some(start + 65));
    let started = recording_name(start, None);
    assert!(
        !name.starts_with('[') && !name.contains(']') && name.ends_with(".wav"),
        "{name}"
    );
    assert!(
        name.contains("__") && started.contains("__"),
        "нет разделителя даты"
    );
    assert!(
        name.len() > started.len(),
        "после остановки нет времени окончания: {name}"
    );
    if !cfg!(windows) {
        assert_eq!(
            started.matches(':').count(),
            1,
            "в стартовом имени только ЧЧ:ММ: {started}"
        );
    }
}

#[test]
fn recording_start_stop_roundtrip() {
    let (mut env, _) = TempDataDir::new("app").with_save_dir("Recordings");
    env.set_var("MR_FAKE_CAPTURE", "1");
    let mut st = RecordingState::default();
    let r = recording::start_recording_inner(&mut st, "split", false);
    assert_eq!(r["ok"].as_bool(), Some(true));
    assert!(st.is_recording);
    let s = recording::stop_recording_inner(&mut st, false);
    assert_eq!(s["ok"].as_bool(), Some(true));
    assert!(!st.is_recording);
}
