//! Бонус hotwords: внутрипоисковый префиксный trie на шагах бима и финальный рескоринг
//! целых слов с проверкой границ токенов (`" "` в GigaAM-v4, `▁` в GigaAM-v3).

mod align;
mod beam;
mod greedy;
mod model;
mod tokenize;
mod trie;

pub use align::{align_to_reference, align_to_reference_timed};
pub use beam::{decode_ctc_beam, decode_ctc_beam_timed};
pub use greedy::{decode_ctc_greedy, decode_ctc_greedy_timed, decode_ctc_greedy_timed_penalized};
pub use model::GigaCTC;

#[derive(Debug, Clone)]
pub struct CtcWord {
    pub text: String,
    pub confidence: f64,
}

#[derive(Debug, Clone)]
pub struct CtcHypothesis {
    pub text: String,
    pub words: Vec<CtcWord>,
}

/// Времена слов относительно начала сегмента; `None` — CTC не дал кадр.
pub type CtcWordTimes = Vec<Option<(f64, f64)>>;
pub type TimedCtcHypothesis = (CtcHypothesis, CtcWordTimes);

#[derive(Debug, Clone)]
pub struct AlignedWord {
    pub text: String,
    pub confidence: f64,
    pub needs_review: bool,
    pub start_sec: f64,
    pub end_sec: f64,
}

#[cfg(test)]
#[path = "ctc_tests.rs"]
mod tests;
