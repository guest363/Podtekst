use serde::Deserialize;

use crate::artifact::{DeadlineSource, SummaryItem, TaskMeta};
use crate::deadline;
use crate::extract;
use crate::parse::ParsedItem;
use crate::preset::{Preset, SectionRole};
use crate::text::{self, Language, Transcript, Utterance};

use super::evidence::cancelled_after;
use super::rerank::{ItemEval, MAX_SOURCE_TURNS};
use super::rules::{
    decision_rejected, decision_topic, hard_facts_supported_with_speakers, numbers_supported,
};

pub const MAX_VERIFY_BATCH: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyKind {
    Decision,
    Task,
    Question,
    AttributedClaim,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyCandidate {
    pub id: usize,
    pub kind: VerifyKind,
    pub text: String,
    pub model_assignee: Option<String>,
    pub model_deadline: Option<String>,
    pub window_turns: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyVerdict {
    pub id: usize,
    pub confirmed: bool,
    pub assignee: Option<String>,
    pub deadline: Option<String>,
    pub turns: Vec<usize>,
}

/// Локальная точечная сверка решений, задач, вопросов и спорной атрибуции по окну реплик.
pub trait ClaimVerifier {
    fn is_active(&self) -> bool {
        true
    }

    fn verify_claims(
        &mut self,
        candidates: &[VerifyCandidate],
        transcript: &Transcript,
        preset: &Preset,
        language: Language,
    ) -> Result<Vec<VerifyVerdict>, String>;
}

/// Заглушка без LLM-проверки: оставляет только детерминированный fast-path.
pub struct NoVerifier;

impl ClaimVerifier for NoVerifier {
    fn is_active(&self) -> bool {
        false
    }

    fn verify_claims(
        &mut self,
        _candidates: &[VerifyCandidate],
        _transcript: &Transcript,
        _preset: &Preset,
        _language: Language,
    ) -> Result<Vec<VerifyVerdict>, String> {
        Ok(Vec::new())
    }
}

#[derive(Deserialize)]
struct RawVerdict {
    id: usize,
    status: String,
    #[serde(default)]
    assignee: Option<String>,
    #[serde(default)]
    deadline: Option<String>,
    #[serde(default)]
    turns: Vec<usize>,
}

pub fn parse_verdicts_json(raw: &str) -> Result<Vec<VerifyVerdict>, String> {
    let trimmed = raw.trim();
    let slice = match (trimmed.find('['), trimmed.rfind(']')) {
        (Some(start), Some(end)) if start <= end => &trimmed[start..=end],
        _ => return Err("в ответе сверки нет JSON-массива".to_owned()),
    };
    let parsed: Vec<RawVerdict> =
        serde_json::from_str(slice).map_err(|e| format!("невалидный JSON сверки: {e}"))?;
    Ok(parsed
        .into_iter()
        .map(|row| VerifyVerdict {
            id: row.id,
            confirmed: row.status.eq_ignore_ascii_case("confirmed"),
            assignee: row.assignee.filter(|s| !s.trim().is_empty()),
            deadline: row.deadline.filter(|s| !s.trim().is_empty()),
            turns: row.turns,
        })
        .collect())
}

/// Пост-аудит вердикта LLM: отказ верификатора окончателен (не перекрывается
/// эвристикой), а подтверждение дополнительно проверяется по числам, именам,
/// дословному сроку и отменам (P10).
pub(super) fn audit_verdict(
    item: &ParsedItem,
    kind: VerifyKind,
    eval: &ItemEval,
    window_turns: &[usize],
    verdict: &VerifyVerdict,
    utterances: &[Utterance],
    known: &[String],
) -> Option<SummaryItem> {
    if !verdict.confirmed {
        return None;
    }
    let mut turns: Vec<usize> = verdict
        .turns
        .iter()
        .copied()
        .filter(|t| window_turns.contains(t) && *t < utterances.len())
        .filter(|&t| !utterances[t].text.trim().is_empty())
        .collect();
    if turns.is_empty() {
        turns = eval
            .source_turns
            .iter()
            .copied()
            .filter(|t| window_turns.contains(t))
            .collect();
    }
    if turns.is_empty() {
        turns = window_turns.to_vec();
    }
    turns.sort_unstable();
    turns.dedup();
    turns.truncate(MAX_SOURCE_TURNS);
    if turns.is_empty() {
        return None;
    }

    match kind {
        VerifyKind::Question | VerifyKind::AttributedClaim => Some(SummaryItem {
            text: item.text.clone(),
            role: item.role,
            task: None,
            source_turns: turns,
        }),
        VerifyKind::Decision => {
            let turns_text = join_texts(&turns, utterances);
            let turns_norm = text::normalize(&turns_text);
            let turns_speakers: Vec<&str> = turns
                .iter()
                .map(|&i| utterances[i].speaker.as_str())
                .collect();
            if !numbers_supported(&item.text, &turns_text)
                || !hard_facts_supported_with_speakers(
                    &item.text,
                    known,
                    &turns_norm,
                    &turns_speakers,
                )
            {
                return None;
            }
            let topic = decision_topic(&item.text);
            let last = turns.iter().copied().max().unwrap_or(0);
            if decision_rejected(&turns_text)
                || cancelled_after(last, &eval.context, &topic, utterances)
            {
                return None;
            }
            Some(SummaryItem {
                text: item.text.clone(),
                role: SectionRole::Decision,
                task: None,
                source_turns: turns,
            })
        }
        VerifyKind::Task => {
            let turns_text = join_texts(&turns, utterances);
            let turns_norm = text::normalize(&turns_text);
            let turns_speakers: Vec<&str> = turns
                .iter()
                .map(|&i| utterances[i].speaker.as_str())
                .collect();
            if !numbers_supported(&item.text, &turns_text)
                || !hard_facts_supported_with_speakers(
                    &item.text,
                    known,
                    &turns_norm,
                    &turns_speakers,
                )
            {
                return None;
            }
            let window_text = join_texts(window_turns, utterances);
            let window_speakers: Vec<&str> = window_turns
                .iter()
                .filter_map(|&i| utterances.get(i).map(|u| u.speaker.as_str()))
                .collect();
            let assignee = verdict
                .assignee
                .as_deref()
                .and_then(|raw| validate_assignee(raw, &window_text, &window_speakers, known));
            let deadline = verdict
                .deadline
                .as_deref()
                .and_then(|raw| validate_deadline(raw, &window_text))
                .or_else(|| deadline::find(utterances, &turns).map(|h| h.phrase));
            let deadline_source = if deadline.is_some() {
                DeadlineSource::Extracted
            } else {
                DeadlineSource::Model
            };
            Some(SummaryItem {
                text: item.text.clone(),
                role: SectionRole::Task,
                task: Some(TaskMeta {
                    assignee,
                    deadline,
                    deadline_source,
                }),
                source_turns: turns,
            })
        }
    }
}

pub(super) fn mentions_known_speaker(item_text: &str, known: &[String]) -> bool {
    if known.is_empty() {
        return false;
    }
    item_text.split_whitespace().any(|word| {
        let clean = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
        clean.chars().next().is_some_and(char::is_uppercase)
            && known.iter().any(|k| extract::person_matches(clean, k))
    })
}

fn join_texts(indices: &[usize], utterances: &[Utterance]) -> String {
    indices
        .iter()
        .filter_map(|&i| utterances.get(i).map(|u| u.text.as_str()))
        .collect::<Vec<_>>()
        .join(" ")
}

fn validate_assignee(
    raw: &str,
    window_text: &str,
    window_speakers: &[&str],
    known: &[String],
) -> Option<String> {
    let clean = raw.trim().trim_matches(['*', '"', '«', '»', '.']).trim();
    if clean.is_empty() || is_absent_assignee(clean) || extract::is_placeholder_name(clean) {
        return None;
    }
    let norm = text::normalize(clean);
    if norm.is_empty() {
        return None;
    }
    if let Some(exact) = known.iter().find(|k| text::normalize(k) == norm) {
        if window_speakers
            .iter()
            .any(|s| extract::person_matches(exact, s))
            || window_text
                .split_whitespace()
                .any(|w| extract::person_matches(w, exact))
        {
            return Some(exact.clone());
        }
    }
    if let Some(&spk) = window_speakers
        .iter()
        .find(|&&s| !extract::is_placeholder_name(s) && extract::person_matches(clean, s))
    {
        return Some(spk.to_owned());
    }
    if window_text
        .split_whitespace()
        .any(|w| extract::person_matches(w, clean))
    {
        return Some(clean.to_owned());
    }
    None
}

fn validate_deadline(raw: &str, window_text: &str) -> Option<String> {
    let clean = raw.trim().trim_matches(['*', '"', '«', '»', '.']).trim();
    if clean.is_empty() || is_absent_deadline(clean) {
        return None;
    }
    let norm_due = text::normalize(clean);
    let norm_win = text::normalize(window_text);
    if norm_due.is_empty() || !text::contains_phrase_normalized(&norm_win, &norm_due) {
        return None;
    }
    if deadline::is_document_date_in_text(window_text, clean) {
        return None;
    }
    Some(clean.to_owned())
}

fn is_absent_assignee(val: &str) -> bool {
    matches!(
        text::normalize(val).as_str(),
        "не назначен"
            | "не назван"
            | "нет"
            | "null"
            | "not assigned"
            | "unassigned"
            | "no assignee"
            | "none"
    )
}

fn is_absent_deadline(val: &str) -> bool {
    matches!(
        text::normalize(val).as_str(),
        "срок не назван" | "не назван" | "нет" | "null" | "no deadline" | "not stated" | "none"
    )
}
