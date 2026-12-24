mod datetime;
mod decisions;
mod facts;
mod numbers;
mod word_numbers;

pub(super) use crate::cues::decision_rejected;
pub(crate) use datetime::find_date_time_turn;
pub(crate) use datetime::numbers_supported_with_speakers;
pub(crate) use decisions::condition_supported;
pub(crate) use decisions::status_quo_revert;
pub(crate) use decisions::strip_ungrounded_condition;
pub(super) use decisions::{
    confirmed_decision, decision_topic, explicit_decision, has_explicit_condition_cue,
    reversal_signal, verbatim_decision,
};
pub(super) use facts::hard_facts_supported_with_speakers;
pub(crate) use numbers::numeric_tokens;
pub(super) use word_numbers::russian_ordinal_ge2;

/// Факт из соседней реплики — не выдумка: сводка законно склеивает контекст.
/// `support` уже нормализован вызывающим: нормализация всего транскрипта на
/// каждый пункт была квадратичной по размеру встречи.
#[cfg(test)]
pub(super) fn hard_facts_supported(
    item: &str,
    known: &[String],
    raw_support: &str,
    support: &str,
) -> bool {
    hard_facts_supported_with_speakers(item, known, raw_support, support, &[])
}

#[cfg(test)]
#[path = "rules_tests.rs"]
mod tests;
