pub mod accel;
pub mod ctc;
pub mod embed;
pub mod features;
mod onnx_patch;
pub mod reranker;
pub mod rnnt;
pub mod segmentation;
pub mod session;
pub mod text_embedder;
pub mod tokenizer;
pub mod unigram;
pub mod vad;
pub mod whisper;

pub use accel::{AccelInfo, ExecutionProviderKind, SessionProfile};
pub use reranker::BgeReranker;
pub use session::OrtSession;
pub use text_embedder::TextEmbedder;

pub(crate) fn argmax(values: &[f32]) -> usize {
    let mut best = 0;
    for (index, &value) in values.iter().enumerate().skip(1) {
        if value > values[best] {
            best = index;
        }
    }
    best
}

pub(crate) fn resolve_name(names: &[String], expected: &str) -> Option<String> {
    names.iter().find(|name| name.as_str() == expected).cloned()
}

fn is_digital_silence(samples: &[f32]) -> bool {
    samples.iter().all(|&sample| sample == 0.0)
}
