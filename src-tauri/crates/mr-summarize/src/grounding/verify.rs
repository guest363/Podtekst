use serde::Deserialize;

use crate::artifact::{DeadlineSource, ItemConfidence, SummaryItem, TaskMeta};
use crate::deadline;
use crate::extract;
use crate::parse::ParsedItem;
use crate::preset::{Preset, SectionRole};
use crate::text::{self, Language, Transcript, Utterance};

use super::evidence::cancelled_after;
use super::rerank::{ItemEval, MAX_SOURCE_TURNS};
use super::rules::{
    decision_rejected, decision_topic, hard_facts_supported_with_speakers,
    numbers_supported_with_speakers,
};

// По одному пункту на вызов: исключает сдвиг id, сокращает контекст в 4 раза и лучше кэшируется.
pub const MAX_VERIFY_BATCH: usize = 1;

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
    pub uncertain: bool,
    pub note: Option<String>,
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
    #[serde(default)]
    id: usize,
    status: String,
    #[serde(default)]
    assignee: Option<String>,
    #[serde(default)]
    deadline: Option<String>,
    #[serde(default)]
    turns: Vec<usize>,
    #[serde(default)]
    note: Option<String>,
}

fn clean_note(raw: Option<&str>) -> Option<String> {
    let raw = raw?.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = raw.trim();
    if trimmed.is_empty() || matches!(trimmed.to_ascii_lowercase().as_str(), "null" | "none" | "-")
    {
        return None;
    }
    let mut out: String = trimmed.chars().take(160).collect();
    out = out.trim().to_owned();
    (!out.is_empty()).then_some(out)
}

fn to_verdict(row: RawVerdict) -> VerifyVerdict {
    let uncertain = row.status.eq_ignore_ascii_case("uncertain");
    VerifyVerdict {
        id: row.id,
        confirmed: row.status.eq_ignore_ascii_case("confirmed"),
        uncertain,
        note: clean_note(row.note.as_deref()),
        assignee: row.assignee.filter(|s| !s.trim().is_empty()),
        deadline: row.deadline.filter(|s| !s.trim().is_empty()),
        turns: row.turns,
    }
}

pub fn parse_verdicts_json(raw: &str) -> Result<Vec<VerifyVerdict>, String> {
    let trimmed = raw.trim();
    if let Some(obj_start) = trimmed.find('{') {
        if trimmed.find('[').is_none_or(|arr| obj_start < arr) {
            let Some(obj_end) = trimmed.rfind('}') else {
                return Err("в ответе сверки нет закрытого JSON-объекта".to_owned());
            };
            if obj_start > obj_end {
                return Err("в ответе сверки повреждён JSON-объект".to_owned());
            }
            let row: RawVerdict = serde_json::from_str(&trimmed[obj_start..=obj_end])
                .map_err(|e| format!("невалидный JSON сверки: {e}"))?;
            return Ok(vec![to_verdict(row)]);
        }
    }
    let slice = match (trimmed.find('['), trimmed.rfind(']')) {
        (Some(start), Some(end)) if start <= end => &trimmed[start..=end],
        _ => return Err("в ответе сверки нет JSON-ответа".to_owned()),
    };
    let parsed: Vec<RawVerdict> =
        serde_json::from_str(slice).map_err(|e| format!("невалидный JSON сверки: {e}"))?;
    Ok(parsed.into_iter().map(to_verdict).collect())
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
    if !verdict.confirmed && !verdict.uncertain {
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

    let (confidence, confidence_note) = if verdict.uncertain {
        (Some(ItemConfidence::Low), verdict.note.clone())
    } else {
        (Some(ItemConfidence::High), None)
    };

    match kind {
        VerifyKind::Question | VerifyKind::AttributedClaim => Some(SummaryItem {
            text: item.text.clone(),
            role: item.role,
            task: None,
            source_turns: turns,
            confidence,
            confidence_note,
        }),
        VerifyKind::Decision => {
            let turns_text = join_texts(&turns, utterances);
            let turns_norm = text::normalize(&turns_text);
            let turns_speakers: Vec<&str> = turns
                .iter()
                .map(|&i| utterances[i].speaker.as_str())
                .collect();
            if !numbers_supported_with_speakers(&item.text, &turns_text, &turns_speakers)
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
                confidence,
                confidence_note,
            })
        }
        VerifyKind::Task => {
            let turns_text = join_texts(&turns, utterances);
            let turns_norm = text::normalize(&turns_text);
            let turns_speakers: Vec<&str> = turns
                .iter()
                .map(|&i| utterances[i].speaker.as_str())
                .collect();
            if !numbers_supported_with_speakers(&item.text, &turns_text, &turns_speakers)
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
                .and_then(|raw| validate_assignee(raw, &window_text, &window_speakers, known))
                .or_else(|| {
                    item.task
                        .as_ref()
                        .and_then(|t| t.assignee.as_deref())
                        .and_then(|raw| {
                            validate_assignee(raw, &window_text, &window_speakers, known)
                        })
                });
            // Срок берём только в +-2 репликах вокруг первичного кластера: широкое
            // окно верификации может содержать чужую дату из другого квартала встречи.
            let deadline_scope = local_deadline_turns(&turns, window_turns);
            let deadline_text = join_texts(&deadline_scope, utterances);
            // При автоматическом доборе срока берём только подтверждённые реплики внутри
            // локального окна, чтобы не тянуть ни дальние кварталы, ни соседние задачи.
            let scoped_turns: Vec<usize> = turns
                .iter()
                .copied()
                .filter(|t| deadline_scope.contains(t))
                .collect();
            let fallback_turns = if scoped_turns.is_empty() {
                &deadline_scope
            } else {
                &scoped_turns
            };
            let deadline = verdict
                .deadline
                .as_deref()
                .and_then(|raw| validate_deadline(raw, &deadline_text))
                .or_else(|| deadline::find(utterances, fallback_turns).map(|h| h.phrase));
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
                confidence,
                confidence_note,
            })
        }
    }
}

fn local_deadline_turns(turns: &[usize], window_turns: &[usize]) -> Vec<usize> {
    let Some(&first) = turns.first() else {
        return Vec::new();
    };
    let mut primary = vec![first];
    for &t in turns.iter().skip(1) {
        if t.abs_diff(first) <= 8 {
            primary.push(t);
        }
    }
    let mut scope: Vec<usize> = window_turns
        .iter()
        .copied()
        .filter(|&w| primary.iter().any(|&p| p.abs_diff(w) <= 2))
        .collect();
    if scope.is_empty() {
        scope = primary;
    }
    scope.sort_unstable();
    scope.dedup();
    scope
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

fn strip_turn_prefix(raw: &str) -> &str {
    if let Some((head, tail)) = raw.split_once('|') {
        let prefix = head
            .trim()
            .trim_start_matches('[')
            .trim_start_matches('#')
            .trim();
        if !prefix.is_empty() && prefix.chars().all(|c| c.is_ascii_digit()) {
            return tail.trim();
        }
    }
    raw
}

fn validate_assignee(
    raw: &str,
    window_text: &str,
    window_speakers: &[&str],
    known: &[String],
) -> Option<String> {
    let trimmed = raw.trim().trim_matches(['*', '"', '«', '»', '.']).trim();
    let clean = strip_turn_prefix(trimmed);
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
    if clean.is_empty() || is_absent_deadline(clean) || deadline::is_filler_deadline(clean) {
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
