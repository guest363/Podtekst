use std::collections::BTreeSet;

use serde::Deserialize;

use crate::artifact::{DeadlineSource, TaskMeta, Warning};
use crate::error::SummaryError;
use crate::parse::{ParsedItem, ParsedSection, ParsedSummary};
use crate::preset::{Preset, SectionRole};
use crate::text::{Language, Utterance};
use crate::{deadline, extract};

use super::parse_map::{clean_event_text, salvage_array_objects, EventKind, ReconciledPlan};

#[derive(Deserialize)]
struct RawSynthesis {
    #[serde(default)]
    decisions: Vec<RawDecision>,
    #[serde(default)]
    tasks: Vec<RawTask>,
    #[serde(default)]
    sections: Vec<RawSection>,
}

#[derive(Deserialize)]
struct RawDecision {
    #[serde(default)]
    section_id: String,
    text: String,
    #[serde(default)]
    condition: Option<String>,
    #[serde(default)]
    event_refs: Vec<String>,
    #[serde(default)]
    turns: Vec<usize>,
}

#[derive(Deserialize)]
struct RawTask {
    #[serde(default)]
    section_id: String,
    action: String,
    #[serde(default)]
    who: Option<String>,
    #[serde(default)]
    due: Option<String>,
    #[serde(default)]
    event_refs: Vec<String>,
    #[serde(default)]
    turns: Vec<usize>,
}

#[derive(Deserialize)]
struct RawSection {
    section_id: String,
    #[serde(default)]
    items: Vec<RawNarrItem>,
}

#[derive(Deserialize)]
struct RawNarrItem {
    text: String,
    #[serde(default)]
    event_refs: Vec<String>,
    #[serde(default)]
    turns: Vec<usize>,
}

pub fn has_salvageable_synthesis(raw: &str) -> bool {
    parse_synthesis_json(raw).is_ok()
}

pub fn merge_synthesis(
    preset: &Preset,
    language: Language,
    plan: &ReconciledPlan,
    utterances: &[Utterance],
    raw: &str,
) -> Result<ParsedSummary, SummaryError> {
    build_summary_from_json(
        preset,
        language,
        raw,
        !utterances.is_empty(),
        |refs, _turns, item_text, allow_far| {
            let evidence = resolve_event_refs(refs, item_text, allow_far, plan);
            let support = evidence
                .iter()
                .filter_map(|&i| utterances.get(i).map(|u| u.text.as_str()))
                .collect::<Vec<_>>()
                .join(" ");
            let speakers = evidence
                .iter()
                .filter_map(|&i| utterances.get(i).map(|u| u.speaker.as_str()))
                .collect();
            (evidence, support, speakers)
        },
    )
    .map(|mut parsed| {
        // Обрыв срезает хвост JSON - обзорные секции; пустые из них добираем событиями,
        // а решения и задачи не трогаем: пустой там список мог быть явным.
        if parsed.parser_recovered > 0 {
            let fallback = fallback_parsed_from_events(preset, language, plan);
            for (section, from_events) in parsed.sections.iter_mut().zip(fallback.sections) {
                let only_absence = section.items.iter().all(|item| {
                    crate::parse::is_absence_item(&section.id, section.role, &item.text)
                });
                if !matches!(section.role, SectionRole::Decision | SectionRole::Task)
                    && only_absence
                    && !from_events.items.is_empty()
                {
                    section.items = from_events.items;
                }
            }
        }
        parsed
    })
}

pub fn parse_single_pass_json(
    preset: &Preset,
    language: Language,
    utterances: &[Utterance],
    raw: &str,
) -> Result<ParsedSummary, SummaryError> {
    build_summary_from_json(
        preset,
        language,
        raw,
        true,
        |_refs, turns, item_text, allow_far| {
            let mut evidence: Vec<usize> = turns
                .iter()
                .copied()
                .filter(|&i| i < utterances.len() && !utterances[i].text.trim().is_empty())
                .collect();
            evidence.sort_unstable();
            evidence.dedup();
            if !allow_far {
                evidence = crate::text::prune_far_turn_cluster(evidence, item_text, |t| {
                    utterances
                        .get(t)
                        .map(|u| u.text.as_str())
                        .unwrap_or_default()
                        .to_owned()
                });
            }
            crate::text::top_relevant_turns(&mut evidence, item_text, utterances, 6);
            let support = evidence
                .iter()
                .map(|&i| utterances[i].text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let speakers = evidence
                .iter()
                .map(|&i| utterances[i].speaker.as_str())
                .collect();
            (evidence, support, speakers)
        },
    )
}

fn build_summary_from_json<'a>(
    preset: &Preset,
    language: Language,
    raw: &str,
    ground_conditions: bool,
    resolve: impl Fn(&[String], &[usize], &str, bool) -> (Vec<usize>, String, Vec<&'a str>),
) -> Result<ParsedSummary, SummaryError> {
    let en = language == Language::En;
    let (parsed, truncated) = parse_synthesis_json(raw)?;

    let mut sections: Vec<ParsedSection> = empty_sections(preset, en);
    let mut injection_flagged = 0usize;

    for dec in parsed.decisions {
        let mut text = normalize_non_task_semicolons(&clean_event_text(&dec.text));
        if text.is_empty() || super::parse_map::is_non_decision_statement(&text) {
            continue;
        }
        if crate::parse::contains_injection(&text)
            || dec
                .condition
                .as_deref()
                .is_some_and(crate::parse::contains_injection)
        {
            injection_flagged += 1;
            continue;
        }
        let (evidence, support_text, support_speakers) =
            resolve(&dec.event_refs, &dec.turns, &text, false);
        if let Some(cond) = dec
            .condition
            .as_deref()
            .map(clean_event_text)
            .filter(|c| !c.is_empty())
        {
            let ok = !condition_already_covered(&text, &cond)
                && (!ground_conditions
                    || crate::grounding::condition_supported(
                        &cond,
                        &support_text,
                        &support_speakers,
                    ));
            if ok {
                let prefix = if en { "condition" } else { "условие" };
                text = format!("{text} ({prefix}: {cond})");
            }
        }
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

    for task in parsed.tasks {
        let action = clean_event_text(&task.action);
        if action.is_empty() {
            continue;
        }
        if crate::parse::contains_injection(&action)
            || task
                .who
                .as_deref()
                .is_some_and(crate::parse::contains_injection)
            || task
                .due
                .as_deref()
                .is_some_and(crate::parse::contains_injection)
        {
            injection_flagged += 1;
            continue;
        }
        let (evidence, _, support_speakers) =
            resolve(&task.event_refs, &task.turns, &action, false);
        let assignee = task
            .who
            .as_deref()
            .map(clean_event_text)
            .filter(|w| !w.is_empty() && !extract::is_placeholder_name(w));
        if extract::is_degenerate_task_text(&action, assignee.as_deref(), &support_speakers) {
            continue;
        }
        let due = task
            .due
            .as_deref()
            .map(clean_event_text)
            .filter(|d| deadline::is_temporal_deadline(d));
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

    for sec in parsed.sections {
        for item in sec.items {
            let text = normalize_non_task_semicolons(&clean_event_text(&item.text));
            if text.is_empty() {
                continue;
            }
            if crate::parse::contains_injection(&text) {
                injection_flagged += 1;
                continue;
            }
            let allow_far = !crate::preset::is_question_section(&sec.section_id)
                && sections
                    .iter()
                    .find(|s| s.id == sec.section_id)
                    .is_some_and(|s| s.role == SectionRole::Plain);
            let (evidence, _, _) = resolve(&item.event_refs, &item.turns, &text, allow_far);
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

    if sections.iter().all(|s| s.items.is_empty()) {
        return Err(SummaryError::InvalidOutput(
            "синтез не вернул ни одного пункта".into(),
        ));
    }

    if !preset.hide_empty {
        let absent = if en {
            "not discussed"
        } else {
            "не обсуждалось"
        };
        for section in &mut sections {
            if section.items.is_empty() {
                section.items.push(ParsedItem {
                    text: absent.to_owned(),
                    role: section.role,
                    task: None,
                    evidence: Vec::new(),
                });
            }
        }
    }

    Ok(ParsedSummary {
        sections,
        warnings: if injection_flagged > 0 {
            vec![Warning::InjectionSuspected]
        } else {
            Vec::new()
        },
        // Обрыв виден снаружи как восстановление после сбоя парсера: итог неполный.
        parser_recovered: usize::from(truncated),
        injection_flagged,
    })
}

pub fn fallback_parsed_from_events(
    preset: &Preset,
    language: Language,
    plan: &ReconciledPlan,
) -> ParsedSummary {
    let en = language == Language::En;
    let mut sections = empty_sections(preset, en);

    for ev in &plan.events {
        if ev.kind == EventKind::Cancelled {
            continue;
        }
        if let Some(target) = sections.iter_mut().find(|s| s.id == ev.section_id) {
            let role = target.role;
            let mut text = if role == SectionRole::Task {
                ev.summary.clone()
            } else {
                normalize_non_task_semicolons(&ev.summary)
            };
            if let Some(ref cond) = ev.condition {
                if role == SectionRole::Decision && !condition_already_covered(&text, cond) {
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

    if !preset.hide_empty {
        let absent = if en {
            "not discussed"
        } else {
            "не обсуждалось"
        };
        for section in &mut sections {
            if section.items.is_empty() {
                section.items.push(ParsedItem {
                    text: absent.to_owned(),
                    role: section.role,
                    task: None,
                    evidence: Vec::new(),
                });
            }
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

/// Второй элемент - ответ оборван и разобран спасением готовых элементов.
fn parse_synthesis_json(raw: &str) -> Result<(RawSynthesis, bool), SummaryError> {
    let trimmed = raw.trim();
    let Some(start) = trimmed.find('{') else {
        return Err(SummaryError::InvalidOutput(
            "в ответе синтеза нет JSON".into(),
        ));
    };
    let slice = &trimmed[start..];
    if let Some(end) = slice.rfind('}') {
        if let Ok(parsed) = serde_json::from_str::<RawSynthesis>(&slice[..=end]) {
            return Ok((parsed, false));
        }
    }
    let decisions: Vec<RawDecision> = salvage_array_objects(slice, "\"decisions\"");
    let tasks: Vec<RawTask> = salvage_array_objects(slice, "\"tasks\"");
    let mut sections: Vec<RawSection> = salvage_array_objects(slice, "\"sections\"");
    if let Some(partial) = salvage_trailing_section(slice) {
        if !sections.iter().any(|s| s.section_id == partial.section_id) {
            sections.push(partial);
        }
    }
    if decisions.is_empty() && tasks.is_empty() && sections.iter().all(|s| s.items.is_empty()) {
        return Err(SummaryError::InvalidOutput(
            "ошибка JSON синтеза: нет завершённых элементов".into(),
        ));
    }
    Ok((
        RawSynthesis {
            decisions,
            tasks,
            sections,
        },
        true,
    ))
}

fn salvage_trailing_section(json: &str) -> Option<RawSection> {
    let sec_pos = json.find("\"sections\"")?;
    let tail = &json[sec_pos..];
    let last_id_pos = tail.rfind("\"section_id\"")?;
    let after_key = &tail[last_id_pos + "\"section_id\"".len()..];
    let colon = after_key.find(':')?;
    let q1 = after_key[colon + 1..].find('"')? + colon + 2;
    let q2 = after_key[q1..].find('"')? + q1;
    let section_id = after_key[q1..q2].to_owned();
    let items: Vec<RawNarrItem> = salvage_array_objects(&after_key[q2..], "\"items\"");
    if items.is_empty() {
        None
    } else {
        Some(RawSection { section_id, items })
    }
}

fn resolve_event_refs(
    refs: &[String],
    item_text: &str,
    allow_far: bool,
    plan: &ReconciledPlan,
) -> Vec<usize> {
    let mut events = Vec::new();
    let mut seen_idx = std::collections::HashSet::new();
    for r in refs {
        if let Some(&idx) = plan.by_id.get(r.trim()) {
            if seen_idx.insert(idx) {
                if let Some(ev) = plan.events.get(idx) {
                    events.push(ev);
                }
            }
        }
    }
    if !allow_far && events.len() >= 2 {
        let min_t = events.iter().flat_map(|ev| ev.turns.iter().copied()).min();
        let max_t = events.iter().flat_map(|ev| ev.turns.iter().copied()).max();
        if let (Some(lo), Some(hi)) = (min_t, max_t) {
            if hi - lo > 40 {
                let item_stems: std::collections::HashSet<String> =
                    crate::text::stem_set(item_text)
                        .into_iter()
                        .filter(|s| s.chars().count() >= 4)
                        .collect();
                let item_nums = crate::grounding::numeric_tokens(item_text);
                let mut best_pos = 0usize;
                let mut best_score = (0usize, 0usize, 0usize, 0usize);
                for (pos, ev) in events.iter().enumerate() {
                    let ev_stems: std::collections::HashSet<String> =
                        crate::text::stem_set(&ev.summary)
                            .into_iter()
                            .filter(|s| s.chars().count() >= 4)
                            .collect();
                    let ev_nums = crate::grounding::numeric_tokens(&ev.summary);
                    let num_hits = ev_nums.intersection(&item_nums).count();
                    let stem_hits = ev_stems.intersection(&item_stems).count();
                    let near_turns: usize = events
                        .iter()
                        .filter(|other| {
                            ev.turns
                                .iter()
                                .any(|&a| other.turns.iter().any(|&b| a.abs_diff(b) <= 40))
                        })
                        .map(|other| other.turns.len())
                        .sum();
                    let cand = (
                        num_hits * 3 + stem_hits,
                        near_turns,
                        ev.turns.len(),
                        usize::MAX - pos,
                    );
                    if cand > best_score {
                        best_score = cand;
                        best_pos = pos;
                    }
                }
                let pri = events[best_pos];
                let pri_stems: std::collections::HashSet<String> =
                    crate::text::stem_set(&pri.summary)
                        .into_iter()
                        .filter(|s| s.chars().count() >= 4)
                        .collect();
                events.retain(|ev| {
                    let within_cluster = ev
                        .turns
                        .iter()
                        .any(|&a| pri.turns.iter().any(|&b| a.abs_diff(b) <= 40));
                    within_cluster
                        || crate::text::stem_set(&ev.summary)
                            .iter()
                            .filter(|s| s.chars().count() >= 4 && pri_stems.contains(*s))
                            .count()
                            >= 2
                });
            }
        }
    }
    let mut turns = BTreeSet::new();
    for ev in events {
        turns.extend(ev.turns.iter().copied());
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
