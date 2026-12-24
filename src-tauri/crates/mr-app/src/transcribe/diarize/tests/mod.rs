use std::collections::{HashMap, HashSet};

use crate::transcribe::clean_speech::SpeechSupport;
use crate::transcribe::echo::FrameClass;
use crate::transcribe::test_support::{
    echo_evidence as base_echo, profile, seg, speaker_info, utt as base_utt, words,
};
use crate::transcribe::{SpeakerInfo, Utterance};

use super::constraint_links::cannot_link_units;
use super::coverage::restore_protected;
use super::profiles::{eligible_clusters, pick_samples, reassign_short_replies};
use super::reconcile::{
    dedupe_cross_channel, merge_utterances, reconcile_channels, refresh_speaker_stats,
};
use super::segments::{
    fill_labels_by_time, fill_unit_labels_by_time, group_segments, merge_quiet_short_with_evidence,
    merge_tiny_clusters, promote_unmatched_utterances, promoted_utterances, short_unit_matches,
    smooth_labels_mono,
};
use super::split::{
    local_region, speaker_change_cuts, split_at_pauses, split_by_word_pauses,
    split_utterance_by_bounds, split_window_region,
};
use super::split::{refine_ch1_utterances, refine_ch1_with_verifier};
use super::text::{move_boundary_words, words_match};
use super::*;
use super::{
    merge_quiet_short, read_profiles_file, split_words_by_bounds, text_similarity, AcoustUnit,
    MIN_LOCAL_EMBED_SEC,
};

fn utt(start: f64, end: f64, speaker: &str, ch: i32, text: &str) -> Utterance {
    base_utt(start, end, speaker, Some(ch), text)
}

fn plain_utt(start: f64, end: f64, text: &str) -> Utterance {
    let mut u = base_utt(start, end, "X", None, text);
    u.diarized = false;
    u.silhouette = 0.0;
    u
}

fn acoust_unit(utterance: usize, start: f64, end: f64, embedding: Vec<f64>) -> AcoustUnit {
    AcoustUnit {
        utterance,
        start,
        end,
        dur: end - start,
        quality: 1.0,
        embedding,
    }
}

fn cos_vec(c: f64) -> Vec<f64> {
    vec![c, (1.0 - c * c).sqrt()]
}

fn echo_evidence(
    total_sec: f64,
    spans: &[(f64, f64, FrameClass)],
) -> crate::transcribe::echo::EchoEvidence {
    base_echo(total_sec, spans, 12.0)
}

mod assignment;
mod core_pipeline;
mod labels;
mod profiles;
mod promote;
mod reconcile;
mod refine_ch1;
mod split;
mod words;
