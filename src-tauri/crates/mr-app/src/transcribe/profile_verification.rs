use std::collections::HashMap;

use mr_ml::onnx::segmentation::Segmentation;

use super::echo::EchoEvidence;

#[cfg(test)]
use super::{SpeakerInfo, Utterance};
#[cfg(test)]
use mr_ml::SpeakerProfile;

mod cards;
mod labeling;
mod runner;

pub(super) use cards::finalize_verified_utterances;
pub(super) use runner::run;

/// Калибровка `ERes2NetV2`: `onnx_real` проверяет различимость голосов на фрагментах от 1,5 с.
const MIN_VERIFY_SEC: f64 = 1.5;

#[derive(Clone, Copy)]
pub(super) struct VerificationInput<'a> {
    pub(super) samples: &'a HashMap<usize, &'a [f32]>,
    pub(super) vad: &'a HashMap<usize, Vec<f32>>,
    pub(super) segmentations: &'a HashMap<usize, Segmentation>,
    pub(super) echo: Option<&'a EchoEvidence>,
}

#[cfg(test)]
use runner::run_with_precomputed;

#[cfg(test)]
fn run_with_embedder(
    utterances: &mut Vec<Utterance>,
    infos: &mut Vec<SpeakerInfo>,
    channels: &HashMap<usize, Vec<f32>>,
    audio: VerificationInput<'_>,
    profiles: &[SpeakerProfile],
    embed: impl FnMut(&[f32]) -> Option<Vec<f64>>,
) {
    let mut empty = HashMap::new();
    run_with_precomputed(
        utterances, infos, channels, audio, profiles, &mut empty, embed,
    );
}

#[cfg(test)]
#[path = "profile_verification_tests.rs"]
mod tests;
