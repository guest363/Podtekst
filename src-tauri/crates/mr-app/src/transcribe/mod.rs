mod artifacts;
mod asr_engine;
mod channel_mix;
mod clean_speech;
mod diag;
pub mod diarize;
pub mod document;
mod echo;
pub mod events;
mod experiment;
pub mod memory;
pub mod report;
mod speaker_assignment;
mod turn_refine;
mod word_dedupe;
mod word_speakers;

use std::path::PathBuf;

mod models;
mod perf;
mod pipeline;
mod profile_verification;

/// Первый класс одновременной речи PyAnnote: 4+ — оверлап, младше — чистые голоса из mr-ml.
pub(super) const OVERLAP_CLASS: u8 = 4;

pub(crate) use models::extract_utterance_embedding;
pub use models::invalidate_models_cache;
pub use pipeline::transcribe_file;

pub use events::{
    clear_queue, emit_model_event, enqueue_transcription, finish_model_events,
    finish_summary_activity, get_queue_status, has_pending_work, is_transcribe_running,
    remove_from_queue, rename_in_queue, spawn_transcription_worker, start_model_download,
    start_summary_activity, take_new_events, transcribing_file,
};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WordConf {
    pub w: String,
    pub conf: f64,
    pub needs_review: bool,
    #[serde(default)]
    pub start_sec: f64,
    #[serde(default)]
    pub end_sec: f64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Utterance {
    pub start: f64,
    pub end: f64,
    pub speaker: String,
    pub channel: Option<i32>,
    pub text: String,
    #[serde(default)]
    pub diarized: bool,
    #[serde(default)]
    pub silhouette: f64,
    #[serde(default)]
    pub words: Vec<WordConf>,
    #[serde(default)]
    pub ctc_used: bool,
}

#[derive(Debug, Clone)]
pub struct SpeakerInfo {
    pub id: String,
    pub name: String,
    pub channel: Option<i32>,
    pub matched: bool,
    pub matched_name: Option<String>,
    pub matched_pack_id: Option<String>,
    pub matched_pack_name: Option<String>,
    pub similarity: f64,
    pub silhouette: f64,
    pub candidates: Vec<(String, f64)>,
    pub embedding: Option<Vec<f64>>,
    pub samples: Vec<Sample>,
    pub utterances_count: usize,
    pub total_speech_sec: f64,
}

#[derive(Debug, Clone)]
pub struct Sample {
    pub start: f64,
    pub end: f64,
    pub dur: f64,
    pub text: String,
    pub full_text: String,
    pub channel: Option<i32>,
}

pub(crate) const MAX_SPEAKERS_LIMIT: usize = 32;

/// Единая валидация границ числа спикеров для CLI и HTTP API (P1).
pub(crate) fn validate_speaker_bounds(
    min_speakers: usize,
    max_speakers: usize,
) -> Result<(), String> {
    if min_speakers > MAX_SPEAKERS_LIMIT || max_speakers > MAX_SPEAKERS_LIMIT {
        return Err(format!(
            "Число спикеров не может превышать {MAX_SPEAKERS_LIMIT}"
        ));
    }
    if min_speakers > 0 && max_speakers > 0 && min_speakers > max_speakers {
        return Err(format!(
            "--min-speakers ({min_speakers}) не может быть больше --max-speakers ({max_speakers})"
        ));
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct TranscribeOptions {
    pub speaker_left: String,
    pub speaker_right: String,
    pub engine: String,
    /// Язык Whisper в виде кода («ru», «en»…); «auto» — определение моделью.
    /// GigaAM игнорирует поле (он одноязычный, русский).
    pub language: String,
    pub min_speakers: usize,
    pub max_speakers: usize,
    pub hotwords: Vec<String>,
    pub ctc_enabled: bool,
}

impl Default for TranscribeOptions {
    fn default() -> Self {
        Self {
            speaker_left: "Я".to_string(),
            speaker_right: "Собеседник".to_string(),
            engine: "auto".to_string(),
            language: "auto".to_string(),
            min_speakers: 0,
            max_speakers: 0,
            hotwords: Vec::new(),
            ctc_enabled: true,
        }
    }
}

pub struct TranscribeReport {
    pub md_path: PathBuf,
    pub txt_path: PathBuf,
    pub json_path: PathBuf,
    pub utterances: usize,
    pub speakers: Vec<String>,
    pub words: usize,
    pub speech_sec: f64,
    pub engine: String,
    pub speaker_method: String,
    pub duration_sec: f64,
}

#[cfg(test)]
pub(super) mod test_support {
    use super::{echo, SpeakerInfo, Utterance, WordConf};
    use mr_ml::onnx::segmentation::{Segmentation, SegmentationWindow};

    pub(super) fn utt(
        start: f64,
        end: f64,
        speaker: &str,
        channel: Option<i32>,
        text: &str,
    ) -> Utterance {
        Utterance {
            start,
            end,
            speaker: speaker.to_string(),
            channel,
            text: text.to_string(),
            diarized: true,
            silhouette: 0.5,
            words: Vec::new(),
            ctc_used: false,
        }
    }

    pub(super) fn word(w: &str, start_sec: f64, end_sec: f64) -> WordConf {
        WordConf {
            w: w.to_string(),
            conf: 1.0,
            needs_review: false,
            start_sec,
            end_sec,
        }
    }

    pub(super) fn words(items: &[(&str, f64, f64)]) -> Vec<WordConf> {
        items.iter().map(|&(w, s, e)| word(w, s, e)).collect()
    }

    pub(super) fn speaker_info(
        name: &str,
        channel: Option<i32>,
        matched: bool,
        embedding: Option<Vec<f64>>,
    ) -> SpeakerInfo {
        SpeakerInfo {
            id: format!("spk_{name}"),
            name: name.to_string(),
            channel,
            matched,
            matched_name: matched.then(|| name.to_string()),
            matched_pack_id: None,
            matched_pack_name: None,
            similarity: if matched { 0.8 } else { 0.0 },
            silhouette: 0.5,
            candidates: Vec::new(),
            embedding,
            samples: Vec::new(),
            utterances_count: 1,
            total_speech_sec: 1.0,
        }
    }

    pub(super) fn profile(name: &str, embedding: Vec<f64>) -> mr_ml::SpeakerProfile {
        mr_ml::SpeakerProfile {
            name: name.to_string(),
            pack_id: String::new(),
            pack_name: String::new(),
            embedding,
            samples_count: 1,
            updated_at: String::new(),
            prototypes: Vec::new(),
            f0_median_hz: None,
        }
    }

    pub(super) fn echo_frames(
        frames: Vec<echo::FrameClass>,
        prominence: f32,
    ) -> echo::EchoEvidence {
        let len = frames.len();
        echo::EchoEvidence {
            delay_samples: 1000,
            delay_sec: 1000.0 / 16_000.0,
            prominence,
            stability: 1.0,
            gain: 0.1,
            noise_floor: 1e-4,
            residual: vec![0.0; len],
            frames,
        }
    }

    pub(super) fn echo_evidence(
        total_sec: f64,
        spans: &[(f64, f64, echo::FrameClass)],
        prominence: f32,
    ) -> echo::EchoEvidence {
        let win = mr_ml::onnx::vad::VAD_WINDOW as f64 / 16_000.0;
        let n = (total_sec / win).ceil() as usize;
        let frames = (0..n)
            .map(|i| {
                let t = i as f64 * win;
                spans
                    .iter()
                    .find(|&&(a, b, _)| t >= a && t < b)
                    .map(|&(_, _, class)| class)
                    .unwrap_or(echo::FrameClass::Uncertain)
            })
            .collect();
        echo_frames(frames, prominence)
    }

    pub(super) fn seg(classes: Vec<u8>) -> Segmentation {
        seg_windows(vec![(0, classes)])
    }

    pub(super) fn seg_windows(windows: Vec<(usize, Vec<u8>)>) -> Segmentation {
        Segmentation {
            frames: Vec::new(),
            windows: windows
                .into_iter()
                .map(|(start_sample, classes)| SegmentationWindow {
                    start_sample,
                    classes,
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{validate_speaker_bounds, MAX_SPEAKERS_LIMIT};

    #[test]
    fn validate_speaker_bounds_rejects_inverted_and_excessive_limits() {
        assert!(validate_speaker_bounds(0, 0).is_ok());
        assert!(validate_speaker_bounds(2, 5).is_ok());
        assert!(validate_speaker_bounds(3, 3).is_ok());
        assert!(validate_speaker_bounds(5, 2).is_err());
        assert!(validate_speaker_bounds(MAX_SPEAKERS_LIMIT + 1, 0).is_err());
        assert!(validate_speaker_bounds(0, MAX_SPEAKERS_LIMIT + 1).is_err());
    }
}
