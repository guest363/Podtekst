use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;
use serde::Deserialize;

use crate::error::SummaryError;
use crate::{deadline, extract};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Agreed,
    ConditionalAgreement,
    Proposal,
    Task,
    FactOrStatus,
    ExistingStatus,
    ExternalExample,
    WishOrComplaint,
    Question,
    RiskOrBlocker,
    Cancelled,
}

impl EventKind {
    pub fn label_ru(self) -> &'static str {
        match self {
            Self::Agreed => "согласовано",
            Self::ConditionalAgreement => "условно_согласовано",
            Self::Proposal => "предложение",
            Self::Task => "задача",
            Self::FactOrStatus => "факт_статус",
            Self::ExistingStatus => "уже_действует",
            Self::ExternalExample => "чужой_кейс",
            Self::WishOrComplaint => "пожелание_жалоба",
            Self::Question => "вопрос",
            Self::RiskOrBlocker => "риск_блокер",
            Self::Cancelled => "отмена",
        }
    }

    pub fn label_en(self) -> &'static str {
        match self {
            Self::Agreed => "agreed",
            Self::ConditionalAgreement => "conditional_agreement",
            Self::Proposal => "proposal",
            Self::Task => "task",
            Self::FactOrStatus => "fact_or_status",
            Self::ExistingStatus => "existing_status",
            Self::ExternalExample => "external_example",
            Self::WishOrComplaint => "wish_or_complaint",
            Self::Question => "question",
            Self::RiskOrBlocker => "risk_or_blocker",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapEvent {
    pub chunk_index: usize,
    pub kind: EventKind,
    pub section_id: Option<String>,
    pub summary: String,
    pub speaker: Option<String>,
    pub assignee: Option<String>,
    pub due: Option<String>,
    pub condition: Option<String>,
    pub turns: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconciledEvent {
    pub event_id: String,
    pub chunk_index: usize,
    pub quarter: usize,
    pub kind: EventKind,
    pub section_id: String,
    pub summary: String,
    pub speaker: Option<String>,
    pub assignee: Option<String>,
    pub due: Option<String>,
    pub condition: Option<String>,
    pub turns: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconciledPlan {
    pub events: Vec<ReconciledEvent>,
    pub cancelled: Vec<ReconciledEvent>,
    pub by_id: HashMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapParseResult {
    pub events: Vec<MapEvent>,
    pub injection_flagged: usize,
}

#[derive(Deserialize)]
struct RawMapResponse {
    #[serde(default)]
    events: Vec<RawMapEvent>,
}

#[derive(Deserialize)]
struct RawMapEvent {
    kind: EventKind,
    #[serde(default)]
    section_id: Option<String>,
    summary: String,
    #[serde(default)]
    speaker: Option<String>,
    #[serde(default)]
    assignee: Option<String>,
    #[serde(default)]
    due: Option<String>,
    #[serde(default)]
    condition: Option<String>,
    #[serde(default)]
    turns: Vec<usize>,
}

fn clean_opt(raw: Option<String>) -> Option<String> {
    let val = clean_event_text(&raw?);
    let lower = val.to_ascii_lowercase();
    if val.is_empty() || matches!(lower.as_str(), "null" | "none" | "нет" | "-") {
        None
    } else {
        Some(val)
    }
}

/// Разбирает JSON-карту чанка и спасает валидные события при обрыве по `max_tokens`.
pub fn parse_map_response_salvaged(
    raw: &str,
    chunk_index: usize,
    chunk_start: usize,
    chunk_end: usize,
    total_turns: usize,
) -> Result<MapParseResult, SummaryError> {
    let trimmed = raw.trim();
    let Some(start) = trimmed.find('{') else {
        return Err(SummaryError::InvalidOutput(
            "в ответе карты нет JSON".into(),
        ));
    };
    let slice = &trimmed[start..];
    let candidate = slice.rfind('}').map(|end| &slice[..=end]).unwrap_or(slice);
    if let Ok(parsed) = serde_json::from_str::<RawMapResponse>(candidate) {
        let (events, injection_flagged) = convert_raw_events(
            parsed.events,
            chunk_index,
            chunk_start,
            chunk_end,
            total_turns,
        );
        return Ok(MapParseResult {
            events,
            injection_flagged,
        });
    }

    let raw_events: Vec<RawMapEvent> = salvage_array_objects(slice, "\"events\"");
    if raw_events.is_empty() {
        return Err(SummaryError::InvalidOutput(
            "оборванный JSON карты не содержит событий".into(),
        ));
    }
    let (events, injection_flagged) =
        convert_raw_events(raw_events, chunk_index, chunk_start, chunk_end, total_turns);
    Ok(MapParseResult {
        events,
        injection_flagged,
    })
}

pub(super) fn salvage_array_objects<T: serde::de::DeserializeOwned>(
    json: &str,
    key: &str,
) -> Vec<T> {
    let Some(pos) = json.find(key) else {
        return Vec::new();
    };
    let Some(arr_rel) = json[pos + key.len()..].find('[') else {
        return Vec::new();
    };
    let rest = &json[pos + key.len() + arr_rel + 1..];
    let mut out = Vec::new();
    let mut in_string = false;
    let mut escaped = false;
    let mut depth = 0usize;
    let mut obj_start: Option<usize> = None;

    for (idx, ch) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_string {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => {
                if depth == 0 {
                    obj_start = Some(idx);
                }
                depth += 1;
            }
            '}' => {
                if depth > 0 {
                    depth -= 1;
                    if depth == 0 {
                        if let Some(s) = obj_start.take() {
                            if let Ok(item) = serde_json::from_str::<T>(&rest[s..=idx]) {
                                out.push(item);
                            }
                        }
                    }
                }
            }
            ']' if depth == 0 => break,
            _ => {}
        }
    }
    out
}

fn convert_raw_events(
    raw: Vec<RawMapEvent>,
    chunk_index: usize,
    chunk_start: usize,
    chunk_end: usize,
    total_turns: usize,
) -> (Vec<MapEvent>, usize) {
    let mut out = Vec::with_capacity(raw.len());
    let mut injections = 0usize;
    for item in raw {
        let summary = clean_event_text(&item.summary);
        if summary.is_empty() {
            continue;
        }
        if crate::parse::contains_injection(&summary)
            || item
                .condition
                .as_deref()
                .is_some_and(crate::parse::contains_injection)
            || item
                .speaker
                .as_deref()
                .is_some_and(crate::parse::contains_injection)
            || item
                .assignee
                .as_deref()
                .is_some_and(crate::parse::contains_injection)
            || item
                .due
                .as_deref()
                .is_some_and(crate::parse::contains_injection)
        {
            injections += 1;
            continue;
        }
        let mut turns: Vec<usize> = item
            .turns
            .into_iter()
            .filter(|&t| t < total_turns)
            .collect();
        turns.sort_unstable();
        turns.dedup();
        // События, ссылающиеся только на контекст до чанка, дублируют предыдущий фрагмент.
        if !turns.is_empty() && !turns.iter().any(|&t| t >= chunk_start && t < chunk_end) {
            continue;
        }
        if turns.is_empty() && chunk_start < total_turns {
            turns.push(chunk_start);
        }
        let section_id = clean_opt(item.section_id).filter(|id| id != "none");
        let speaker = clean_opt(item.speaker).filter(|w| !extract::is_placeholder_name(w));
        let assignee = (item.kind == EventKind::Task)
            .then(|| clean_opt(item.assignee).filter(|w| !extract::is_placeholder_name(w)))
            .flatten();
        if item.kind == EventKind::Task {
            let spks: Vec<&str> = speaker.as_deref().into_iter().collect();
            if extract::is_degenerate_task_text(&summary, assignee.as_deref(), &spks) {
                continue;
            }
        }
        let due = clean_opt(item.due).filter(|d| deadline::is_temporal_deadline(d));
        let condition = clean_opt(item.condition);
        out.push(MapEvent {
            chunk_index,
            kind: item.kind,
            section_id,
            summary,
            speaker,
            assignee,
            due,
            condition,
            turns,
        });
    }
    (out, injections)
}

pub fn clean_event_text(raw: &str) -> String {
    static ARTIFACTS: OnceLock<Vec<Regex>> = OnceLock::new();
    let res = ARTIFACTS.get_or_init(|| {
        [
            r"\(\s*(?:спикер|кто|speaker|who)\s*=[^)]*\)",
            r"\[(?:#?\d+(?:\s*,\s*#?\d+)*|E\d{2})\]",
        ]
        .iter()
        .map(|p| Regex::new(p).expect("artifact scrub regex"))
        .collect()
    });
    let mut work = raw.trim().to_owned();
    for re in res {
        work = re.replace_all(&work, " ").into_owned();
    }
    let compact = work.split_whitespace().collect::<Vec<_>>().join(" ");
    clip_chars(&compact, 260)
}

pub(crate) fn is_open_uncertainty(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.ends_with('?') {
        return true;
    }
    let norm = crate::text::normalize(trimmed);
    [
        "неясно",
        "неизвестно",
        "остается открытым",
        "вопрос о",
        "вопрос кто",
        "unclear",
        "unknown",
        "open question",
    ]
    .iter()
    .any(|m| crate::text::contains_phrase_normalized(&norm, m))
}

pub(crate) fn is_non_decision_statement(raw: &str) -> bool {
    if is_open_uncertainty(raw) {
        return true;
    }
    let norm = crate::text::normalize(raw);
    let single_party_or_missing = [
        "утверждает что",
        "считает что",
        "заявляет что",
        "полагает что",
        "настаивает на",
        "ссылается на",
        "просит суд",
        "возражает против",
        "не предоставил",
        "не представил",
        "claims that",
        "argues that",
        "requests the court",
        "failed to provide",
    ]
    .iter()
    .any(|m| crate::text::contains_phrase_normalized(&norm, m));
    if !single_party_or_missing {
        return false;
    }
    let has_agreement_or_ruling = [
        "решили",
        "договорились",
        "постановили",
        "определил",
        "назначил",
        "отказал",
        "удовлетворил",
        "утвердили",
        "согласовали",
        "фиксируем",
        "agreed",
        "decided",
        "ordered",
        "scheduled",
        "ruled",
    ]
    .iter()
    .any(|m| crate::text::contains_phrase_normalized(&norm, m));
    !has_agreement_or_ruling
}

pub(crate) fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut byte_end = text
        .char_indices()
        .nth(max_chars)
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    if let Some(ws) = text[..byte_end].rfind(char::is_whitespace) {
        if ws > byte_end / 2 {
            byte_end = ws;
        }
    }
    text[..byte_end].trim_end().to_owned()
}
