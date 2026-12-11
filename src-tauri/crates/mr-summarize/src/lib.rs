pub mod artifact;
pub mod chunk;
pub mod classify;
pub mod cues;
pub mod deadline;
pub mod error;
mod extract;
pub mod grounding;
mod noise;
pub mod parse;
pub mod preset;
pub mod prompt;
pub mod qa;
pub mod structured;
pub mod text;

pub use artifact::{
    ArtifactClassification, DeadlineSource, Generator, ItemConfidence, PresetInfo, Provenance,
    SourceInfo, SummaryArtifact, SummaryBody, SummaryItem, SummaryRecord, SummarySection, TaskMeta,
    Timings, Warning,
};
pub use classify::{classify, validate_source, Classification, Confidence, Metrics, Signal};
pub use error::{Result, SummaryError};
pub use grounding::{
    ClaimVerifier, NoReranker, NoVerifier, PairScorer, VerifyCandidate, VerifyKind, VerifyVerdict,
};
pub use preset::{Detail, Preset, PresetKind, ProtocolMode, SectionRole, SectionSpec};
pub use text::{Language, Style, Transcript, Utterance};
