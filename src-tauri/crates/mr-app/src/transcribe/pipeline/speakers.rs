use std::borrow::Cow;
use std::collections::HashMap;
use std::time::Instant;

use mr_ml::onnx::segmentation::{Segmentation, SegmentationModel};

use super::super::diag::{stage_begin, stage_end};
use super::super::diarize;
use super::super::echo::EchoEvidence;
use super::super::experiment::{self, Embedding};
use super::super::models::ModelSet;
use super::super::perf;
use super::super::word_dedupe;
use super::super::word_speakers;
use super::super::{SpeakerInfo, TranscribeOptions, Utterance};

pub(super) type EventCallback<'a> = &'a dyn Fn(u8, &str);

pub(super) struct Input<'a> {
    pub(super) channel_samples: &'a HashMap<usize, Vec<f32>>,
    pub(super) frontend_samples: &'a HashMap<usize, Cow<'a, [f32]>>,
    pub(super) chan_list: &'a [(usize, String)],
    pub(super) channel_vad: &'a HashMap<usize, Vec<f32>>,
    pub(super) channel_utts: HashMap<usize, Vec<Utterance>>,
    pub(super) echo: Option<EchoEvidence>,
    pub(super) models: &'a mut ModelSet,
    pub(super) opts: &'a TranscribeOptions,
    pub(super) is_stereo: bool,
    pub(super) on_event: EventCallback<'a>,
    pub(super) precomputed_segs: Option<HashMap<usize, Option<Segmentation>>>,
}

pub(super) fn run_channel_segmentation(
    ch: usize,
    samples: &[f32],
    vad_probs: Option<&[f32]>,
    model: Option<&mut SegmentationModel>,
    on_event: Option<EventCallback<'_>>,
) -> Option<Segmentation> {
    let segmentation_started = Instant::now();
    let _perf_seg = perf::stage("diar_seg");
    if let Some(on_event) = on_event {
        on_event(80, "Ищу одновременную речь…");
    }
    model.and_then(|model| {
        let result = match vad_probs {
            Some(probs) => model.segment_with_vad(samples, probs),
            None => model.segment(samples),
        };
        match result {
            Ok(result) => {
                let overlap_frames = result
                    .frames
                    .iter()
                    .filter(|&&class| class >= super::super::OVERLAP_CLASS)
                    .count();
                log::debug!(
                    target: "diar",
                    ch = ch as i64,
                    windows = result.windows.len(),
                    frames = result.frames.len(),
                    overlap_frames = overlap_frames,
                    elapsed_ms = segmentation_started.elapsed().as_millis() as u64;
                    "ev=diar.segmentation"
                );
                Some(result)
            }
            Err(error) => {
                log::warn!(
                    target: "diar",
                    ch = ch as i64,
                    reason = "segmentation_failed",
                    error = error.to_string();
                    "ev=diar.profile.load"
                );
                crate::note!("PyAnnote segmentation недоступна: {error}");
                None
            }
        }
    })
}

pub(super) fn run(input: Input<'_>) -> (Vec<SpeakerInfo>, Vec<Utterance>, Vec<String>) {
    let Input {
        channel_samples,
        frontend_samples,
        chan_list,
        channel_vad,
        mut channel_utts,
        echo,
        models,
        opts,
        is_stereo,
        on_event,
        mut precomputed_segs,
    } = input;
    let diar_stage = Instant::now();
    let _perf = perf::stage("diar");
    stage_begin("diar");
    if !models.diar_loaded {
        let _perf_models = perf::stage("diar_models");
        models.ensure_diar();
    }
    let profiles = diarize::load_profiles();
    let verify_samples: HashMap<usize, &[f32]> = chan_list
        .iter()
        .map(|(ch, _label)| {
            let samples: &[f32] = match experiment::current().embedding {
                Embedding::Raw => channel_samples[ch].as_slice(),
                Embedding::Frontend | Embedding::UnitNorm => frontend_samples[ch].as_ref(),
            };
            (*ch, samples)
        })
        .collect();
    let both_active = is_stereo
        && chan_list
            .iter()
            .all(|(ch, _)| channel_utts.get(ch).is_some_and(|u| !u.is_empty()));
    let mut speakers_info: Vec<SpeakerInfo> = vec![];
    let mut all_utts: Vec<Utterance> = vec![];
    let mut channel_trees: HashMap<usize, word_speakers::DiarIntervalTree> = HashMap::new();
    let mut segmentations = HashMap::new();
    for (ch, label) in chan_list.iter() {
        let samples: &[f32] = verify_samples[ch];
        let raw_channel = channel_samples[ch].as_slice();
        log::debug!(
            target: "diar",
            ch = *ch as i64,
            normalized = !std::ptr::eq(samples.as_ptr(), raw_channel.as_ptr())
                || samples.len() != raw_channel.len();
            "ev=diar.embedding_frontend"
        );
        let source_utts = channel_utts.remove(ch).unwrap_or_default();
        super::geometry::write("asr", *ch, &source_utts);
        let segmentation = if source_utts.is_empty() {
            None
        } else if let Some(seg_opt) = precomputed_segs.as_mut().and_then(|map| map.remove(ch)) {
            seg_opt
        } else if models.embed.is_some() {
            run_channel_segmentation(
                *ch,
                &frontend_samples[ch],
                channel_vad.get(ch).map(Vec::as_slice),
                models.segmentation.as_mut(),
                Some(on_event),
            )
        } else {
            None
        };
        let perf_split = perf::stage("diar_split");
        let paused_utts = diarize::split_by_word_pauses(&source_utts, 0.8);
        // Микрофон (ch=0) не делим по паузам, чтобы не дробить остаточное эхо;
        // системный канал (ch=1) и моно несут несколько удалённых голосов.
        let diar_utts = if is_stereo && *ch == 0 {
            paused_utts
        } else {
            on_event(80, "Делю речь на паузы для спикеров…");
            diarize::split_at_pauses(&frontend_samples[ch], &paused_utts)
        };
        on_event(80, "Ищу смену голоса внутри реплик…");
        // Эхо бывает только в микрофонном канале (системный канал — источник).
        let ch_echo = if *ch == 0 { echo.as_ref() } else { None };
        let mut diar_utts = diarize::split_long_by_speaker_change(
            &frontend_samples[ch],
            diar_utts,
            &mut models.embed,
            segmentation.as_ref(),
            ch_echo,
            &|pct, msg| on_event(pct, msg),
        );
        drop(perf_split);
        let (prefix, ch_idx) = if is_stereo {
            (
                if *ch == 0 {
                    "Участник"
                } else {
                    "Собеседник"
                },
                Some(*ch as i32),
            )
        } else {
            ("Собеседник", None)
        };
        let (ch_min_speakers, ch_max_speakers) = channel_speaker_bounds(
            is_stereo,
            both_active,
            *ch,
            opts.min_speakers,
            opts.max_speakers,
        );
        super::geometry::write("pre-cluster", *ch, &diar_utts);
        let (mut infos, mut voice_runs) = diarize::diarize_channel(
            samples,
            &mut diar_utts,
            ch_idx,
            label,
            prefix,
            &mut models.embed,
            segmentation.as_ref(),
            channel_vad.get(ch).map(Vec::as_slice),
            ch_echo,
            &profiles,
            ch_min_speakers,
            ch_max_speakers,
            &|pct, msg| on_event(pct, msg),
        );
        let mut merged_into_primary = false;
        if is_stereo && both_active && opts.max_speakers == 1 && *ch == 1 {
            if let Some(primary) = speakers_info.first().cloned() {
                for utterance in &mut diar_utts {
                    utterance.speaker = primary.name.clone();
                }
                for info in &mut infos {
                    info.name = primary.name.clone();
                    info.matched = primary.matched;
                    info.matched_name = primary.matched_name.clone();
                    info.matched_pack_id = primary.matched_pack_id.clone();
                    info.matched_pack_name = primary.matched_pack_name.clone();
                    info.candidates = primary.candidates.clone();
                }
                for run in &mut voice_runs {
                    run.speaker = primary.name.clone();
                }
                merged_into_primary = true;
            }
        }
        super::geometry::write("acoustic", *ch, &diar_utts);
        let tree = word_speakers::DiarIntervalTree::new(&diar_utts);
        let document = document_utterances(&source_utts, &tree);
        let mut document = word_speakers::detach_overlap_words(document, &voice_runs);
        extend_last_to_source_end(&mut document, &source_utts);
        if !is_stereo || *ch != 0 {
            super::super::turn_refine::refine_channel_turns(
                &mut document,
                samples,
                &infos,
                &voice_runs,
                segmentation.as_ref(),
                channel_vad.get(ch).map(Vec::as_slice),
                models.embed.as_mut(),
            );
        }
        // После слияния в первичного спикера карточка ch1 лишь дублировала бы его имя:
        // общая статистика и так считается по имени реплики.
        if !merged_into_primary {
            speakers_info.extend(infos);
        }
        if cfg!(debug_assertions) {
            let runs_dump: Vec<serde_json::Value> = voice_runs
                .iter()
                .map(|run| {
                    serde_json::json!({
                        "start": run.start,
                        "end": run.end,
                        "speaker": crate::logging::speaker_token(&run.speaker),
                    })
                })
                .collect();
            crate::logging::write_artifact_json(
                &format!("diar/ch{ch}.voice_runs.json"),
                &serde_json::json!({ "runs": runs_dump }),
            );
        }
        super::geometry::write("document", *ch, &document);
        all_utts.extend(document);
        channel_trees.insert(*ch, tree);
        if let Some(segmentation) = segmentation {
            segmentations.insert(*ch, segmentation);
        }
    }
    if let Some(evidence) = echo.as_ref() {
        let before = all_utts.len();
        let pre_sec_by_speaker = ch0_speech_sec(&all_utts);
        let changed = word_dedupe::dedupe_words(
            &mut all_utts,
            channel_samples,
            evidence,
            channel_trees.get(&0),
        );
        if changed > 0 && evidence.is_strong() {
            clear_echo_poisoned_cards(&mut speakers_info, &all_utts, &pre_sec_by_speaker);
        }
        if changed > 0 {
            diarize::refresh_speaker_stats(&mut speakers_info, &all_utts);
        }
        log::debug!(
            target: "diar",
            changed = changed,
            before = before,
            after = all_utts.len();
            "ev=diar.word_dedupe"
        );
    }
    // Один и тот же голос в микрофоне и системе — одна карточка, а не два
    // разных «Участник N» / «Собеседник N». Дубли эха схлопываем до одной фразы.
    diarize::reconcile_channels(&mut speakers_info, &mut all_utts);
    diarize::dedupe_cross_channel_with_echo(
        &mut all_utts,
        &speakers_info,
        channel_samples,
        echo.as_ref(),
    );
    all_utts.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.speaker.cmp(&b.speaker)));
    let mut merged = diarize::merge_utterances(all_utts);
    on_event(92, "Проверяю голоса отдельных реплик…");
    super::super::profile_verification::run(
        &mut merged,
        &mut speakers_info,
        channel_samples,
        super::super::profile_verification::VerificationInput {
            samples: &verify_samples,
            vad: channel_vad,
            segmentations: &segmentations,
            echo: echo.as_ref(),
        },
        &mut models.embed,
        &profiles,
    );
    if opts.min_speakers == 0
        && diarize::merge_verified_cards(&mut speakers_info, &mut merged, is_stereo)
    {
        super::super::profile_verification::finalize_verified_utterances(
            &mut merged,
            &mut speakers_info,
            channel_samples,
            echo.as_ref(),
        );
    }
    if let Some(extractor) = models.embed.as_mut() {
        let (runs, windows) = extractor.take_counts();
        perf::add_embed(runs, windows);
    }
    stage_end("diar", diar_stage);
    diarize::refresh_speaker_stats(&mut speakers_info, &merged);
    if cfg!(debug_assertions) {
        let speaker_summary: Vec<serde_json::Value> = speakers_info
            .iter()
            .map(|info| {
                let mut value = serde_json::json!({
                    "id": crate::logging::speaker_token(&info.name),
                    "utts": info.utterances_count,
                    "speech_sec": info.total_speech_sec,
                    "silhouette": info.silhouette,
                    "similarity": info.similarity,
                    "matched": info.matched,
                    "candidates": info.candidates.iter().map(|(name, score)| {
                        serde_json::json!({
                            "name": crate::logging::speaker_token(name),
                            "similarity": score,
                        })
                    }).collect::<Vec<_>>(),
                });
                if crate::logging::dump_full() {
                    value["embedding"] = serde_json::json!(info.embedding);
                }
                value
            })
            .collect();
        crate::logging::write_artifact_json(
            "diar/summary.json",
            &serde_json::json!({"speakers": speaker_summary}),
        );
    }
    let speakers: Vec<String> = {
        let mut s = vec![];
        for u in merged.iter() {
            if !s.contains(&u.speaker) {
                s.push(u.speaker.clone());
            }
        }
        if s.is_empty() {
            s = speakers_info.iter().map(|x| x.name.clone()).collect();
        }
        s
    };
    (speakers_info, merged, speakers)
}

/// Последнее CTC-слово может недокрыть ASR-сегмент; без этого хвост речи
/// выпадает из RTTM и DER получает ложный miss.
fn extend_last_to_source_end(document: &mut [Utterance], source_utts: &[Utterance]) {
    let Some(source_end) = source_utts
        .iter()
        .filter(|utterance| !utterance.text.trim().is_empty())
        .map(|utterance| utterance.end)
        .max_by(f64::total_cmp)
    else {
        return;
    };
    let Some(last) = document.last_mut() else {
        return;
    };
    if source_end > last.end && source_end - last.end <= f64::from(super::SEGMENT_GAP_SEC) {
        last.end = source_end;
    }
}

/// Пустые VAD-группы участвуют только в диаризации: в документ они не идут.
fn document_utterances(
    source_utts: &[Utterance],
    tree: &word_speakers::DiarIntervalTree,
) -> Vec<Utterance> {
    source_utts
        .iter()
        .filter(|utterance| !utterance.text.trim().is_empty())
        .flat_map(|utterance| word_speakers::split_utterance_by_word_speakers(utterance, tree))
        .collect()
}

fn ch0_speech_sec(utterances: &[Utterance]) -> HashMap<String, f64> {
    let mut totals = HashMap::new();
    for utterance in utterances.iter().filter(|u| u.channel == Some(0)) {
        *totals.entry(utterance.speaker.clone()).or_insert(0.0) +=
            (utterance.end - utterance.start).max(0.0);
    }
    totals
}

/// Когда >50% речи незаматченной карточки `ch=0` ушло в эхо, её додедупный
/// центроид и кандидаты построены по чужим голосам из динамиков и ложно
/// приклеивают `ch=0` к удалённому спикеру при сверке каналов.
fn clear_echo_poisoned_cards(
    infos: &mut [SpeakerInfo],
    utterances: &[Utterance],
    pre_sec: &HashMap<String, f64>,
) {
    let post_sec = ch0_speech_sec(utterances);
    for info in infos.iter_mut() {
        if info.channel != Some(0) || info.matched {
            continue;
        }
        let before = pre_sec.get(&info.name).copied().unwrap_or(0.0);
        let after = post_sec.get(&info.name).copied().unwrap_or(0.0);
        if before > 0.0 && after < before * 0.5 {
            info.embedding = None;
            info.candidates.clear();
            info.similarity = 0.0;
            info.silhouette = 0.0;
        }
    }
}

/// Пользователь задаёт число спикеров на всю встречу, а не на каждый канал:
/// в активном стерео ch0 (микрофон) не дробится принудительно, а ch1 получает остаток.
fn channel_speaker_bounds(
    is_stereo: bool,
    both_active: bool,
    ch: usize,
    min_speakers: usize,
    max_speakers: usize,
) -> (usize, usize) {
    if !is_stereo || !both_active {
        return (min_speakers, max_speakers);
    }
    if ch == 0 {
        (0, max_speakers)
    } else {
        let min = min_speakers.saturating_sub(1);
        let max = if max_speakers > 1 {
            max_speakers - 1
        } else {
            max_speakers
        };
        (min, max)
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::test_support::{speaker_info, utt};
    use super::*;

    fn utterance(start: f64, end: f64, text: &str) -> Utterance {
        let mut u = utt(start, end, "Собеседник", Some(0), text);
        u.diarized = false;
        u.silhouette = 0.0;
        u
    }

    #[test]
    fn textless_vad_group_reaches_diarization_but_not_document() {
        let source = vec![utterance(0.0, 2.0, "раз два"), utterance(2.0, 5.0, "")];
        let samples = vec![0.1f32; 16000 * 6];
        let diar_utts = diarize::split_at_pauses(&samples, &source);
        assert!(diar_utts.iter().any(|u| u.text.is_empty()));
        let tree = word_speakers::DiarIntervalTree::new(&diar_utts);

        let doc_utts = document_utterances(&source, &tree);
        assert!(!doc_utts.is_empty());
        assert!(doc_utts.iter().all(|u| !u.text.is_empty()));
    }

    #[test]
    fn echo_poisoned_ch0_centroid_is_cleared_after_dedupe() {
        let mut utts = vec![
            utterance(0.0, 10.0, "эхо"),
            utterance(10.0, 20.0, "эхо"),
            utterance(30.0, 31.5, "местная речь"),
        ];
        for u in &mut utts {
            u.speaker = "Я".to_string();
        }
        let pre = ch0_speech_sec(&utts);
        let mut remaining = utterance(30.0, 31.5, "местная речь");
        remaining.speaker = "Я".to_string();

        let mut card = speaker_info("Я", Some(0), false, Some(vec![1.0, 0.0]));
        card.similarity = 0.65;
        card.candidates = vec![("Спикер 1".to_string(), 0.65)];
        let mut infos = vec![card];
        clear_echo_poisoned_cards(&mut infos, &[remaining], &pre);
        assert!(infos[0].embedding.is_none());
        assert!(infos[0].candidates.is_empty());
        assert_eq!(infos[0].similarity, 0.0);
    }

    #[test]
    fn last_document_utterance_extends_to_source_end_without_jumping_pause() {
        let mut doc_close = vec![utterance(0.0, 59.8, "хвост")];
        extend_last_to_source_end(&mut doc_close, &[utterance(0.0, 60.0, "хвост")]);
        assert!((doc_close[0].end - 60.0).abs() < 1e-9);

        let mut doc_gap = vec![utterance(0.0, 59.8, "хвост")];
        extend_last_to_source_end(&mut doc_gap, &[utterance(0.0, 60.5, "хвост")]);
        assert!((doc_gap[0].end - 59.8).abs() < 1e-9);
    }

    #[test]
    fn stereo_speaker_bounds_reserve_mic_without_splitting_user() {
        for (stereo, active_ch0, ch, min_s, max_s, expected) in [
            (true, true, 0, 3, 3, (0, 3)),
            (true, true, 1, 3, 3, (2, 2)),
            (true, true, 0, 2, 2, (0, 2)),
            (true, true, 1, 2, 2, (1, 1)),
            (true, true, 0, 0, 0, (0, 0)),
            (true, true, 1, 0, 0, (0, 0)),
            (true, false, 1, 3, 3, (3, 3)),
            (false, false, 0, 3, 3, (3, 3)),
        ] {
            assert_eq!(
                channel_speaker_bounds(stereo, active_ch0, ch, min_s, max_s),
                expected
            );
        }
    }
}
