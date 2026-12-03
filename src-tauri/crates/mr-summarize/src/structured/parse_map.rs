use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;
use serde::Deserialize;

use crate::error::SummaryError;
use crate::preset::{Preset, SectionRole};
use crate::{deadline, extract};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Agreed,
    ConditionalAgreement,
    Proposal,
    Task,
    FactOrStatus,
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
    pub topics: Vec<String>,
    pub events: Vec<ReconciledEvent>,
    pub by_id: HashMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapParseResult {
    pub topics: Vec<String>,
    pub events: Vec<MapEvent>,
    pub injection_flagged: usize,
}

#[derive(Deserialize)]
struct RawMapResponse {
    #[serde(default)]
    topics: Vec<String>,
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
    if let Ok(parsed) = serde_json::from_str::<RawMapResponse>(slice) {
        let topics = parsed
            .topics
            .into_iter()
            .map(|t| clean_event_text(&t))
            .filter(|t| !t.is_empty())
            .take(3)
            .collect();
        let (events, injection_flagged) = convert_raw_events(
            parsed.events,
            chunk_index,
            chunk_start,
            chunk_end,
            total_turns,
        );
        return Ok(MapParseResult {
            topics,
            events,
            injection_flagged,
        });
    }

    let raw_events = salvage_event_objects(slice);
    if raw_events.is_empty() {
        return Err(SummaryError::InvalidOutput(
            "оборванный JSON карты не содержит событий".into(),
        ));
    }
    let (events, injection_flagged) =
        convert_raw_events(raw_events, chunk_index, chunk_start, chunk_end, total_turns);
    Ok(MapParseResult {
        topics: Vec::new(),
        events,
        injection_flagged,
    })
}

fn salvage_event_objects(json_prefix: &str) -> Vec<RawMapEvent> {
    let Some(events_pos) = json_prefix.find("\"events\"") else {
        return Vec::new();
    };
    let Some(arr_rel) = json_prefix[events_pos..].find('[') else {
        return Vec::new();
    };
    let rest = &json_prefix[events_pos + arr_rel + 1..];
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
                            if let Ok(ev) = serde_json::from_str::<RawMapEvent>(&rest[s..=idx]) {
                                out.push(ev);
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
        if crate::parse::contains_injection(&summary) {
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
        let due = clean_opt(item.due).filter(|d| !deadline::is_filler_deadline(d));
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
            r"(?i)\bЧасть\s+\d+\b\s*[:.—-]?\s*",
            r"(?i)\bQ[1-4](?:\s*[–-]\s*Q?[1-4])?\b\s*[:.—-]?\s*",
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

fn section_by_role(preset: &Preset, role: SectionRole) -> Option<String> {
    preset
        .sections
        .iter()
        .find(|s| s.role == role)
        .map(|s| s.id.as_ref().to_owned())
}

fn section_by_id(preset: &Preset, ids: &[&str]) -> Option<String> {
    ids.iter()
        .find_map(|id| preset.sections.iter().find(|s| s.id == *id))
        .map(|s| s.id.as_ref().to_owned())
}

fn default_section_for(kind: EventKind, preset: &Preset) -> String {
    match kind {
        EventKind::Agreed | EventKind::ConditionalAgreement => {
            section_by_role(preset, SectionRole::Decision)
        }
        EventKind::Task => section_by_role(preset, SectionRole::Task)
            .or_else(|| section_by_role(preset, SectionRole::Decision)),
        EventKind::Question | EventKind::RiskOrBlocker => {
            section_by_id(preset, &["questions", "open_topics", "blockers"])
                .or_else(|| section_by_role(preset, SectionRole::Status))
        }
        EventKind::Proposal => {
            section_by_id(preset, &["questions", "open_topics", "main", "brief"])
        }
        EventKind::FactOrStatus | EventKind::Cancelled => {
            section_by_role(preset, SectionRole::Status)
        }
    }
    .unwrap_or_else(|| {
        preset
            .sections
            .first()
            .map(|s| s.id.as_ref().to_owned())
            .unwrap_or_else(|| "brief".to_owned())
    })
}

pub(super) fn valid_section_id(raw: Option<&str>, kind: EventKind, preset: &Preset) -> String {
    if let Some(id) = raw {
        if let Some(spec) = preset.sections.iter().find(|s| s.id == id) {
            let mismatch = matches!(
                (kind, spec.role),
                (
                    EventKind::Proposal | EventKind::Question | EventKind::FactOrStatus,
                    SectionRole::Decision | SectionRole::Task
                )
            );
            if !mismatch {
                return spec.id.as_ref().to_owned();
            }
        }
    }
    default_section_for(kind, preset)
}
