use std::f64::consts::TAU;

use mr_ml::onnx::segmentation::{Segmentation, SegmentationWindow};
use mr_ml::{SpeakerProfile, EMBEDDING_DIM};

use super::*;

use crate::transcribe::echo::EchoEvidence;

const SR: f64 = 16_000.0;
const TONE_LOCAL: f32 = 440.0;
const TONE_REMOTE: f32 = 880.0;
const TONE_THIRD: f32 = 660.0;
const TONE_FOURTH: f32 = 990.0;

struct ToneEmbedder;

impl VoiceEmbedder for ToneEmbedder {
    fn embed(&mut self, samples_16k: &[f32]) -> Result<Option<Vec<f64>>, String> {
        Ok(Some(tone_embedding(samples_16k)))
    }

    fn embed_batch(&mut self, chunks: &[&[f32]]) -> Result<Vec<Option<Vec<f64>>>, String> {
        Ok(chunks
            .iter()
            .map(|&chunk| Some(tone_embedding(chunk)))
            .collect())
    }
}

// Амплитудные корреляции с опорными тонами: фаза окна не влияет на направление
// вектора, один голос даёт косинус около единицы, разные — около нуля.
fn tone_embedding(chunk: &[f32]) -> Vec<f64> {
    let mut local = (0.0f64, 0.0f64);
    let mut remote = (0.0f64, 0.0f64);
    for (i, &sample) in chunk.iter().enumerate() {
        let t = i as f64 / SR;
        let x = sample as f64;
        local.0 += x * (TAU * TONE_LOCAL as f64 * t).sin();
        local.1 += x * (TAU * TONE_LOCAL as f64 * t).cos();
        remote.0 += x * (TAU * TONE_REMOTE as f64 * t).sin();
        remote.1 += x * (TAU * TONE_REMOTE as f64 * t).cos();
    }
    let amp_local = local.0.hypot(local.1);
    let amp_remote = remote.0.hypot(remote.1);
    let norm = amp_local.hypot(amp_remote);
    let mut vector = vec![0.0; EMBEDDING_DIM];
    if norm > 1e-9 {
        vector[0] = amp_local / norm;
        vector[1] = amp_remote / norm;
    }
    vector
}

fn fill_tone(samples: &mut [f32], start_sec: f64, end_sec: f64, freq: f32) {
    let lo = (start_sec * SR) as usize;
    let hi = (end_sec * SR) as usize;
    for (i, slot) in samples[lo..hi].iter_mut().enumerate() {
        let t = (lo + i) as f64 / SR;
        *slot = 0.1 * (TAU * freq as f64 * t).sin() as f32;
    }
}

fn voiced(total_sec: f64, spans: &[(f64, f64, f32)]) -> Vec<f32> {
    let mut samples = vec![0.0f32; (total_sec * SR) as usize];
    for &(start, end, freq) in spans {
        fill_tone(&mut samples, start, end, freq);
    }
    samples
}

fn voice_profile(name: &str, pack_id: &str, freq: f32) -> SpeakerProfile {
    let mut chunk = vec![0.0f32; SR as usize];
    fill_tone(&mut chunk, 0.0, 1.0, freq);
    SpeakerProfile {
        name: name.to_string(),
        pack_id: pack_id.to_string(),
        pack_name: String::new(),
        embedding: tone_embedding(&chunk),
        samples_count: 1,
        updated_at: String::new(),
        prototypes: Vec::new(),
        f0_median_hz: None,
    }
}

// Окно сегментации на весь кусок: классы 1..=3 по сетке FRAME_SAMPLES,
// пустой frames не маскирует чистую речь (классы ниже OVERLAP_CLASS).
fn classed_window(switch_frame: usize, total_frames: usize) -> Segmentation {
    let mut classes = vec![1u8; total_frames];
    for class in &mut classes[switch_frame..] {
        *class = 2;
    }
    Segmentation {
        frames: Vec::new(),
        windows: vec![SegmentationWindow {
            start_sample: 0,
            classes,
        }],
    }
}

struct Run {
    infos: Vec<SpeakerInfo>,
    utterances: Vec<Utterance>,
    voice_timeline: Vec<Utterance>,
    events: Vec<u8>,
}

#[allow(clippy::too_many_arguments)]
fn run_diarize<'a>(
    samples: &'a [f32],
    utterances: &'a mut Vec<Utterance>,
    channel_idx: Option<i32>,
    embedder: Option<&'a mut dyn VoiceEmbedder>,
    segmentation: Option<&'a Segmentation>,
    echo: Option<&'a EchoEvidence>,
    profiles: &'a [SpeakerProfile],
    min_speakers: usize,
    max_speakers: usize,
    on_event: &'a dyn Fn(u8, &str),
) -> (Vec<SpeakerInfo>, Vec<Utterance>) {
    diarize_channel(
        samples,
        utterances,
        channel_idx,
        "Собеседник",
        "Собеседник",
        embedder,
        segmentation,
        None,
        echo,
        profiles,
        min_speakers,
        max_speakers,
        on_event,
    )
}

type EventSink = (
    Box<dyn Fn(u8, &str)>,
    std::rc::Rc<std::cell::RefCell<Vec<u8>>>,
);

fn event_sink() -> EventSink {
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = events.clone();
    let on_event = Box::new(move |pct: u8, _msg: &str| sink.borrow_mut().push(pct));
    (on_event, events)
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

fn channel_snapshot(run: &Run) -> serde_json::Value {
    serde_json::json!({
        "infos": run.infos.iter().map(|info| serde_json::json!({
            "name": info.name,
            "matched": info.matched,
            "matched_name": info.matched_name,
            "matched_pack_id": info.matched_pack_id,
            "matched_pack_name": info.matched_pack_name,
            "utterances_count": info.utterances_count,
            "total_speech_sec": round3(info.total_speech_sec),
            "samples": info.samples.iter().map(|sample| serde_json::json!({
                "start": round3(sample.start),
                "end": round3(sample.end),
                "dur": round3(sample.dur),
                "channel": sample.channel,
                "text": sample.text,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "utterances": run.utterances.iter().map(|utterance| serde_json::json!({
            "speaker": utterance.speaker,
            "start": round3(utterance.start),
            "end": round3(utterance.end),
            "channel": utterance.channel,
            "diarized": utterance.diarized,
            "silhouette": round3(utterance.silhouette),
        })).collect::<Vec<_>>(),
        "voice_timeline": run.voice_timeline.iter().map(|utterance| serde_json::json!({
            "speaker": utterance.speaker,
            "start": round3(utterance.start),
            "end": round3(utterance.end),
        })).collect::<Vec<_>>(),
        "events": run.events,
    })
}

fn check_snapshot(actual: &serde_json::Value, fixture: &str) {
    let expected: serde_json::Value =
        serde_json::from_str(fixture).expect("фикстура-снимок должна быть корректным JSON");
    assert_eq!(
        serde_json::to_string_pretty(actual).unwrap(),
        serde_json::to_string_pretty(&expected).unwrap(),
        "снимок диаризации разошёлся"
    );
}

fn two_voices() -> (Vec<f32>, Vec<Utterance>) {
    let samples = voiced(10.0, &[(0.0, 4.0, TONE_LOCAL), (6.0, 10.0, TONE_REMOTE)]);
    let utterances = vec![
        plain_utt(0.0, 4.0, "фрагмент речи первого голоса"),
        plain_utt(6.0, 10.0, "фрагмент речи второго голоса"),
    ];
    (samples, utterances)
}

#[test]
fn dva_golosa_mono_auto_poluchayut_raznye_imena_s_prefiksom() {
    let (samples, utterances) = two_voices();
    let mut diar_utts = utterances;
    let (on_event, events) = event_sink();
    let (infos, voice_timeline) = run_diarize(
        &samples,
        &mut diar_utts,
        None,
        Some(&mut ToneEmbedder),
        None,
        None,
        &[],
        0,
        0,
        &on_event,
    );
    let run = Run {
        infos,
        utterances: diar_utts,
        voice_timeline,
        events: events.borrow().clone(),
    };
    check_snapshot(
        &channel_snapshot(&run),
        include_str!("snapshots/s1-dva-golosa.json"),
    );
    assert_eq!(run.infos.len(), 2);
    let names: Vec<&str> = run.infos.iter().map(|info| info.name.as_str()).collect();
    assert_eq!(names, vec!["Собеседник 1", "Собеседник 2"]);
    assert!(run.infos.iter().all(|info| !info.matched));
}

#[test]
fn max_speakers_odin_svodit_golosa_v_odin_klaster() {
    let (samples, utterances) = two_voices();
    let mut diar_utts = utterances;
    let (on_event, events) = event_sink();
    let (infos, voice_timeline) = run_diarize(
        &samples,
        &mut diar_utts,
        None,
        Some(&mut ToneEmbedder),
        None,
        None,
        &[],
        0,
        1,
        &on_event,
    );
    let run = Run {
        infos,
        utterances: diar_utts,
        voice_timeline,
        events: events.borrow().clone(),
    };
    check_snapshot(
        &channel_snapshot(&run),
        include_str!("snapshots/s2-odin-klaster.json"),
    );
    assert_eq!(run.infos.len(), 1);
    assert_eq!(run.infos[0].name, "Собеседник");
    assert!(run
        .utterances
        .iter()
        .all(|utterance| utterance.speaker == "Собеседник" && utterance.diarized));
}

#[test]
fn profili_dayut_imena_i_priznak_matched() {
    let (samples, utterances) = two_voices();
    let profiles = [
        voice_profile("голос 440", "pack-440", TONE_LOCAL),
        voice_profile("голос 880", "pack-880", TONE_REMOTE),
    ];
    let mut diar_utts = utterances;
    let (on_event, events) = event_sink();
    let (infos, voice_timeline) = run_diarize(
        &samples,
        &mut diar_utts,
        None,
        Some(&mut ToneEmbedder),
        None,
        None,
        &profiles,
        0,
        0,
        &on_event,
    );
    let run = Run {
        infos,
        utterances: diar_utts,
        voice_timeline,
        events: events.borrow().clone(),
    };
    check_snapshot(
        &channel_snapshot(&run),
        include_str!("snapshots/s3-profili.json"),
    );
    assert_eq!(run.infos.len(), 2);
    assert!(run
        .infos
        .iter()
        .all(|info| info.matched && info.matched_name.as_deref() == Some(info.name.as_str())));
    assert_eq!(run.infos[0].matched_pack_id.as_deref(), Some("pack-440"));
    assert_eq!(run.infos[1].matched_pack_id.as_deref(), Some("pack-880"));
}

#[test]
fn dlinnyy_klaster_matchitsya_pervym_i_ne_konkuriruet_s_korotkim() {
    let samples = voiced(8.0, &[(0.0, 4.0, TONE_LOCAL), (6.0, 7.2, TONE_REMOTE)]);
    let utterances = vec![
        plain_utt(0.0, 4.0, "длинный фрагмент первого голоса"),
        plain_utt(6.0, 7.2, "короткая реплика второго голоса"),
    ];
    let profiles = [voice_profile("голос 440", "pack-440", TONE_LOCAL)];
    let mut diar_utts = utterances;
    let (on_event, events) = event_sink();
    let (infos, voice_timeline) = run_diarize(
        &samples,
        &mut diar_utts,
        None,
        Some(&mut ToneEmbedder),
        None,
        None,
        &profiles,
        0,
        0,
        &on_event,
    );
    let run = Run {
        infos,
        utterances: diar_utts,
        voice_timeline,
        events: events.borrow().clone(),
    };
    check_snapshot(
        &channel_snapshot(&run),
        include_str!("snapshots/s4-dlinnyy-i-korotkiy.json"),
    );
    assert_eq!(run.infos.len(), 2);
    let matched: Vec<&SpeakerInfo> = run.infos.iter().filter(|info| info.matched).collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].matched_name.as_deref(), Some("голос 440"));
    assert!(run
        .infos
        .iter()
        .any(|info| !info.matched && info.name == "Собеседник 1"));
}

#[test]
fn echo_gushaet_prolezanie_na_ch0_a_ch1_dorazbivaetsya() {
    // Микрофон: локальный голос и пролезание системного звука; эхо-свидетельство
    // не даёт пролезанию стать отдельным голосом.
    let ch0_samples = voiced(7.0, &[(0.0, 3.0, TONE_LOCAL), (3.5, 6.5, TONE_REMOTE)]);
    let ch0_echo = base_echo(
        7.0,
        &[
            (0.0, 3.0, FrameClass::LocalOnly),
            (3.0, 3.5, FrameClass::Uncertain),
            (3.5, 6.5, FrameClass::EchoOnly),
            (6.5, 7.0, FrameClass::Uncertain),
        ],
        31.0,
    );
    let mut ch0_utts = vec![
        plain_utt(0.0, 3.0, "локальная речь"),
        plain_utt(3.5, 6.5, "пролезание системного звука"),
    ];
    let (ch0_on_event, ch0_events) = event_sink();
    let (ch0_infos, ch0_timeline) = run_diarize(
        &ch0_samples,
        &mut ch0_utts,
        Some(0),
        Some(&mut ToneEmbedder),
        None,
        Some(&ch0_echo),
        &[],
        0,
        0,
        &ch0_on_event,
    );
    let ch0_run = Run {
        infos: ch0_infos,
        utterances: ch0_utts,
        voice_timeline: ch0_timeline,
        events: ch0_events.borrow().clone(),
    };

    // Системный канал: реплика [6, 14] со сменой голоса в 7.2 с (доля первого
    // голоса в реплике ниже порога значимости — разбиение делает доразбиватель).
    // Слова с таймкодами и паузой на стыке дают доразбивателю границу.
    let ch1_samples = voiced(
        14.0,
        &[
            (0.0, 4.0, TONE_THIRD),
            (6.0, 7.2, TONE_THIRD),
            (7.2, 14.0, TONE_FOURTH),
        ],
    );
    let ch1_segmentation = classed_window(426, 830);
    let mut ch1_mixed = plain_utt(6.0, 14.0, "реплика со сменой голоса");
    ch1_mixed.words = words(&[("слово", 6.0, 7.0), ("другое", 7.3, 14.0)]);
    let mut ch1_utts = vec![plain_utt(0.0, 4.0, "фрагмент первого голоса"), ch1_mixed];
    let (ch1_on_event, ch1_events) = event_sink();
    let (ch1_infos, ch1_timeline) = run_diarize(
        &ch1_samples,
        &mut ch1_utts,
        Some(1),
        Some(&mut ToneEmbedder),
        Some(&ch1_segmentation),
        None,
        &[],
        0,
        0,
        &ch1_on_event,
    );
    let ch1_run = Run {
        infos: ch1_infos,
        utterances: ch1_utts,
        voice_timeline: ch1_timeline,
        events: ch1_events.borrow().clone(),
    };

    let snapshot = serde_json::json!({
        "ch0": channel_snapshot(&ch0_run),
        "ch1": channel_snapshot(&ch1_run),
    });
    check_snapshot(&snapshot, include_str!("snapshots/s5-echo-i-ch1.json"));
    assert_eq!(ch0_run.infos.len(), 1, "пролезание не стало вторым голосом");
    assert_eq!(ch0_run.infos[0].name, "Собеседник");
    assert_eq!(ch1_run.utterances.len(), 3);
    assert_ne!(
        ch1_run.utterances[2].speaker, ch1_run.utterances[1].speaker,
        "доразбиватель отделяет хвост реплики со сменой голоса"
    );
}

#[test]
fn segmentatsiya_s_dvumya_klassami_delit_repliku() {
    // Реплика [3, 10]: первый голос до 5 с, второй после; в реплике 2/5 и 5/7 —
    // доля второго ≥ 25 % реплики, первого ≥ 1 с и ≥ 25 %.
    let samples = voiced(
        10.0,
        &[
            (0.0, 3.0, TONE_LOCAL),
            (3.0, 5.0, TONE_LOCAL),
            (5.0, 10.0, TONE_REMOTE),
        ],
    );
    let utterances = vec![
        plain_utt(0.0, 3.0, "фрагмент первого голоса"),
        plain_utt(3.0, 10.0, "реплика со сменой голоса"),
    ];
    let segmentation = classed_window(296, 593);
    let mut diar_utts = utterances;
    let (on_event, events) = event_sink();
    let (infos, voice_timeline) = run_diarize(
        &samples,
        &mut diar_utts,
        None,
        Some(&mut ToneEmbedder),
        Some(&segmentation),
        None,
        &[],
        0,
        0,
        &on_event,
    );
    let run = Run {
        infos,
        utterances: diar_utts,
        voice_timeline,
        events: events.borrow().clone(),
    };
    check_snapshot(
        &channel_snapshot(&run),
        include_str!("snapshots/s6-split-repliki.json"),
    );
    assert_eq!(run.utterances.len(), 3);
    assert!(run
        .utterances
        .windows(2)
        .all(|pair| pair[0].start <= pair[1].start));
    assert_eq!(
        run.utterances[1].speaker, run.utterances[0].speaker,
        "первая часть разрезанной реплики держит голос начала"
    );
    assert_ne!(
        run.utterances[2].speaker, run.utterances[0].speaker,
        "хвост реплики уходит второму голосу"
    );
}

#[test]
fn bez_embeddera_vsem_replikam_imya_po_umolchaniyu() {
    let (samples, utterances) = two_voices();
    let mut diar_utts = utterances;
    let (on_event, events) = event_sink();
    let (infos, voice_timeline) = run_diarize(
        &samples,
        &mut diar_utts,
        None,
        None,
        None,
        None,
        &[],
        0,
        0,
        &on_event,
    );
    let run = Run {
        infos,
        utterances: diar_utts,
        voice_timeline,
        events: events.borrow().clone(),
    };
    check_snapshot(
        &channel_snapshot(&run),
        include_str!("snapshots/s7-bez-embeddera.json"),
    );
    assert_eq!(run.infos.len(), 1);
    assert!(!run.infos[0].matched);
    assert!(run
        .utterances
        .iter()
        .all(|utterance| utterance.speaker == "Собеседник" && utterance.diarized));
    assert!(run.events.is_empty());
}
