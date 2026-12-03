use std::collections::BTreeSet;

use serde::Deserialize;

use crate::artifact::{DeadlineSource, TaskMeta, Warning};
use crate::error::SummaryError;
use crate::parse::{ParsedItem, ParsedSection, ParsedSummary};
use crate::preset::{Preset, SectionRole};
use crate::text::Language;
use crate::{deadline, extract};

use super::parse_map::{clean_event_text, EventKind, ReconciledPlan};

#[derive(Deserialize)]
struct RawCallA {
    #[serde(default)]
    decisions: Vec<RawCallADecision>,
    #[serde(default)]
    tasks: Vec<RawCallATask>,
}

#[derive(Deserialize)]
struct RawCallADecision {
    #[serde(default)]
    section_id: String,
    text: String,
    #[serde(default)]
    condition: Option<String>,
    #[serde(default)]
    event_refs: Vec<String>,
}

#[derive(Deserialize)]
struct RawCallATask {
    #[serde(default)]
    section_id: String,
    action: String,
    #[serde(default)]
    who: Option<String>,
    #[serde(default)]
    due: Option<String>,
    #[serde(default)]
    event_refs: Vec<String>,
}

#[derive(Deserialize)]
struct RawCallB {
    #[serde(default)]
    sections: Vec<RawCallBSection>,
}

#[derive(Deserialize)]
struct RawCallBSection {
    section_id: String,
    #[serde(default)]
    items: Vec<RawCallBItem>,
}

#[derive(Deserialize)]
struct RawCallBItem {
    text: String,
    #[serde(default)]
    event_refs: Vec<String>,
}

/// Собирает итоговый `ParsedSummary` из ответов Call 3A и Call 3B, переводя
/// строковые ссылки `"E00"` в индексы реплик `evidence` для модуля заземления.
pub fn merge_synthesis_outputs(
    preset: &Preset,
    language: Language,
    plan: &ReconciledPlan,
    raw_a: Option<&str>,
    raw_b: Option<&str>,
) -> Result<ParsedSummary, SummaryError> {
    let en = language == Language::En;
    let call_a: Option<RawCallA> = match raw_a {
        Some(raw) => Some(parse_json_object(raw)?),
        None => None,
    };
    let call_b: Option<RawCallB> = match raw_b {
        Some(raw) => Some(parse_json_object(raw)?),
        None => None,
    };

    let mut sections: Vec<ParsedSection> = empty_sections(preset, en);
    let mut injection_flagged = 0usize;

    if let Some(a) = call_a {
        for dec in a.decisions {
            let mut text = normalize_non_task_semicolons(&clean_event_text(&dec.text));
            if text.is_empty() {
                continue;
            }
            if crate::parse::contains_injection(&text) {
                injection_flagged += 1;
                continue;
            }
            if let Some(cond) = dec
                .condition
                .as_deref()
                .map(clean_event_text)
                .filter(|c| !c.is_empty())
            {
                if !condition_already_covered(&text, &cond) {
                    let prefix = if en { "condition" } else { "условие" };
                    text = format!("{text} ({prefix}: {cond})");
                }
            }
            let evidence = resolve_event_refs(&dec.event_refs, plan);
            push_to_section(
                &mut sections,
                &dec.section_id,
                SectionRole::Decision,
                ParsedItem {
                    text,
                    role: SectionRole::Decision,
                    task: None,
                    evidence,
                },
            );
        }
        for task in a.tasks {
            let action = clean_event_text(&task.action);
            if action.is_empty() {
                continue;
            }
            if crate::parse::contains_injection(&action) {
                injection_flagged += 1;
                continue;
            }
            let evidence = resolve_event_refs(&task.event_refs, plan);
            let assignee = task
                .who
                .as_deref()
                .map(clean_event_text)
                .filter(|w| !w.is_empty() && !extract::is_placeholder_name(w));
            let due = task
                .due
                .as_deref()
                .map(clean_event_text)
                .filter(|d| !d.is_empty() && !deadline::is_filler_deadline(d));
            push_to_section(
                &mut sections,
                &task.section_id,
                SectionRole::Task,
                ParsedItem {
                    text: action,
                    role: SectionRole::Task,
                    task: Some(TaskMeta {
                        assignee,
                        deadline: due,
                        deadline_source: DeadlineSource::Model,
                    }),
                    evidence,
                },
            );
        }
    }

    if let Some(b) = call_b {
        for sec in b.sections {
            for item in sec.items {
                let text = normalize_non_task_semicolons(&clean_event_text(&item.text));
                if text.is_empty() {
                    continue;
                }
                if crate::parse::contains_injection(&text) {
                    injection_flagged += 1;
                    continue;
                }
                let evidence = resolve_event_refs(&item.event_refs, plan);
                if let Some(target) = sections.iter_mut().find(|s| s.id == sec.section_id) {
                    let role = target.role;
                    target.items.push(ParsedItem {
                        text,
                        role,
                        task: None,
                        evidence,
                    });
                }
            }
        }
    }

    if sections.iter().all(|s| s.items.is_empty()) {
        return Err(SummaryError::InvalidOutput(
            "синтез не вернул ни одного пункта".into(),
        ));
    }

    Ok(ParsedSummary {
        sections,
        warnings: if injection_flagged > 0 {
            vec![Warning::InjectionSuspected]
        } else {
            Vec::new()
        },
        parser_recovered: 0,
        injection_flagged,
    })
}

/// Резервный заземлённый перевод событий Stage 2 напрямую в `ParsedSummary`,
/// если финальный синтез Call 3A/3B вернул невалидный ответ.
pub fn fallback_parsed_from_events(
    preset: &Preset,
    language: Language,
    plan: &ReconciledPlan,
) -> ParsedSummary {
    let en = language == Language::En;
    let mut sections = empty_sections(preset, en);

    for ev in &plan.events {
        if let Some(target) = sections.iter_mut().find(|s| s.id == ev.section_id) {
            let role = target.role;
            let mut text = ev.summary.clone();
            if let Some(ref cond) = ev.condition {
                if role == SectionRole::Decision
                    && !text.to_lowercase().contains(&cond.to_lowercase())
                {
                    let prefix = if en { "condition" } else { "условие" };
                    text = format!("{text} ({prefix}: {cond})");
                }
            }
            let task = (role == SectionRole::Task).then(|| TaskMeta {
                assignee: ev.assignee.clone(),
                deadline: ev.due.clone(),
                deadline_source: DeadlineSource::Model,
            });
            target.items.push(ParsedItem {
                text,
                role,
                task,
                evidence: ev.turns.clone(),
            });
        }
    }

    ParsedSummary {
        sections,
        warnings: Vec::new(),
        parser_recovered: 0,
        injection_flagged: 0,
    }
}

fn empty_sections(preset: &Preset, en: bool) -> Vec<ParsedSection> {
    preset
        .sections
        .iter()
        .map(|s| ParsedSection {
            id: s.id.as_ref().to_owned(),
            title: if en {
                s.title_en.as_ref().to_owned()
            } else {
                s.title_ru.as_ref().to_owned()
            },
            role: s.role,
            items: Vec::new(),
        })
        .collect()
}

fn parse_json_object<T: for<'de> Deserialize<'de>>(raw: &str) -> Result<T, SummaryError> {
    let trimmed = raw.trim();
    let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) else {
        return Err(SummaryError::InvalidOutput(
            "в ответе синтеза нет JSON".into(),
        ));
    };
    if start > end {
        return Err(SummaryError::InvalidOutput("повреждён JSON синтеза".into()));
    }
    serde_json::from_str(&trimmed[start..=end])
        .map_err(|e| SummaryError::InvalidOutput(format!("ошибка JSON синтеза: {e}")))
}

fn resolve_event_refs(refs: &[String], plan: &ReconciledPlan) -> Vec<usize> {
    let mut turns = BTreeSet::new();
    for r in refs {
        if let Some(&idx) = plan.by_id.get(r.trim()) {
            if let Some(ev) = plan.events.get(idx) {
                turns.extend(ev.turns.iter().copied());
            }
        }
    }
    turns.into_iter().take(6).collect()
}

fn push_to_section(
    sections: &mut [ParsedSection],
    preferred_id: &str,
    role: SectionRole,
    item: ParsedItem,
) {
    let target = sections
        .iter()
        .position(|s| s.id == preferred_id && s.role == role)
        .or_else(|| sections.iter().position(|s| s.role == role));
    if let Some(idx) = target {
        sections[idx].items.push(item);
    }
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
        EventKind::Question => section_by_id(preset, &["questions", "open_topics"])
            .or_else(|| section_by_role(preset, SectionRole::Status)),
        EventKind::RiskOrBlocker => section_by_id(preset, &["blockers", "brief", "main"])
            .or_else(|| section_by_role(preset, SectionRole::Status)),
        EventKind::Proposal => {
            section_by_id(preset, &["questions", "open_topics", "main", "brief"])
        }
        EventKind::FactOrStatus
        | EventKind::ExistingStatus
        | EventKind::ExternalExample
        | EventKind::WishOrComplaint
        | EventKind::Cancelled => section_by_role(preset, SectionRole::Status),
    }
    .unwrap_or_else(|| {
        preset
            .sections
            .first()
            .map(|s| s.id.as_ref().to_owned())
            .unwrap_or_else(|| "brief".to_owned())
    })
}

fn condition_already_covered(text: &str, cond: &str) -> bool {
    if text.to_lowercase().contains(&cond.to_lowercase()) {
        return true;
    }
    // Перефраз самой формулировки решения в поле condition не добавляет новой оговорки.
    let cond_stems = crate::text::stem_set(cond);
    if cond_stems.is_empty() {
        return true;
    }
    let text_stems = crate::text::stem_set(text);
    let overlap = cond_stems.intersection(&text_stems).count();
    overlap * 4 >= cond_stems.len() * 3
}

fn normalize_non_task_semicolons(text: &str) -> String {
    if !text.contains(';') {
        return text.to_owned();
    }
    text.split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn valid_section_id(raw: Option<&str>, kind: EventKind, preset: &Preset) -> String {
    if let Some(spec) = raw.and_then(|id| preset.sections.iter().find(|s| s.id == id)) {
        let disallowed_action = matches!(
            (kind, spec.role),
            (
                EventKind::Proposal
                    | EventKind::Question
                    | EventKind::FactOrStatus
                    | EventKind::ExistingStatus
                    | EventKind::ExternalExample
                    | EventKind::WishOrComplaint,
                SectionRole::Decision | SectionRole::Task
            )
        );
        let disallowed_question =
            matches!(kind, EventKind::ExistingStatus | EventKind::ExternalExample)
                && matches!(spec.id.as_ref(), "questions" | "open_topics");
        if !disallowed_action && !disallowed_question {
            return spec.id.as_ref().to_owned();
        }
    }
    default_section_for(kind, preset)
}
