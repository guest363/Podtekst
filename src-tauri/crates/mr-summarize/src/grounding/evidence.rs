use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;

use crate::artifact::{DeadlineSource, SummaryItem, TaskMeta, Warning};
use crate::extract::{self, TaskKind};
use crate::parse::{ParsedItem, ParsedSummary};
use crate::preset::{Preset, SectionRole};
use crate::text::{self, Transcript, Utterance};
use crate::{cues, deadline};

use super::push_once;
use super::rerank::{ItemEval, MAX_SOURCE_TURNS, NEURAL_ACTION_MIN_PROB};
use super::rules::{confirmed_decision, decision_topic, hard_facts_supported, verbatim_decision};

pub(super) fn needs_support(role: SectionRole) -> bool {
    matches!(role, SectionRole::Decision | SectionRole::Task)
}

pub(super) fn check(
    parsed: &ParsedSummary,
    evals: &[Vec<ItemEval>],
    transcript: &Transcript,
    preset: &Preset,
    known: &[String],
    warnings: &mut Vec<Warning>,
) -> Vec<Option<SummaryItem>> {
    let utterances = &transcript.utterances;
    let stems: Vec<_> = utterances
        .iter()
        .map(|turn| text::stem_set(&turn.text))
        .collect();

    let mut output = Vec::new();
    for (sec_idx, section) in parsed.sections.iter().enumerate() {
        if !needs_support(section.role) {
            continue;
        }
        for (item_idx, item) in section.items.iter().enumerate() {
            let eval = &evals[sec_idx][item_idx];
            if eval.is_housekeeping {
                output.push(None);
                continue;
            }
            if !preset.hide_empty
                && crate::parse::is_absence_item(&section.id, section.role, &item.text)
            {
                output.push(Some(SummaryItem {
                    text: item.text.clone(),
                    role: section.role,
                    task: None,
                    source_turns: Vec::new(),
                }));
                continue;
            }
            if eval.neural_applied && eval.max_prob < NEURAL_ACTION_MIN_PROB {
                push_dropped_warning(section.role, warnings);
                output.push(None);
                continue;
            }

            let verified = match section.role {
                SectionRole::Decision => verify_decision(item, eval, utterances, &stems, known),
                SectionRole::Task => verify_task(item, eval, utterances, &stems, known),
                _ => None,
            };

            match (section.role, &verified) {
                (SectionRole::Decision, None) => push_once(warnings, Warning::DecisionWithoutCue),
                (SectionRole::Task, None) => push_once(warnings, Warning::ItemsDroppedUnsupported),
                (SectionRole::Task, Some(verified_item)) => {
                    emit_task_warnings(item, verified_item, warnings);
                }
                _ => {}
            }
            output.push(verified);
        }
    }
    output
}

fn push_dropped_warning(role: SectionRole, warnings: &mut Vec<Warning>) {
    match role {
        SectionRole::Decision => push_once(warnings, Warning::DecisionWithoutCue),
        SectionRole::Task => push_once(warnings, Warning::ItemsDroppedUnsupported),
        _ => {}
    }
}

fn emit_task_warnings(asked: &ParsedItem, verified: &SummaryItem, warnings: &mut Vec<Warning>) {
    let (who, due) = verified.task.as_ref().map(fields).unwrap_or_default();
    let (asked_who, asked_due) = asked.task.as_ref().map(fields).unwrap_or_default();
    if asked_who.is_some() && who.is_none() {
        push_once(warnings, Warning::AssigneeNotStated);
    }
    if asked_due != due {
        push_once(
            warnings,
            if due.is_some() {
                Warning::DeadlineRecovered
            } else {
                Warning::DeadlineNotStated
            },
        );
    }
}

fn fields(task: &TaskMeta) -> (Option<&str>, Option<&str>) {
    (task.assignee.as_deref(), task.deadline.as_deref())
}

fn verify_decision(
    item: &ParsedItem,
    eval: &ItemEval,
    utterances: &[Utterance],
    stems: &[HashSet<String>],
    known: &[String],
) -> Option<SummaryItem> {
    if utterances.is_empty() || eval.candidates.is_empty() {
        return None;
    }
    let topic = decision_topic(&item.text);
    let ordered = prioritized_turns(eval, &topic, stems);

    for &turn_idx in &ordered {
        let source = &utterances[turn_idx].text;
        let norm = text::normalize(source);
        if !numbers_supported(&item.text, source) || !hard_facts_supported(&item.text, known, &norm)
        {
            continue;
        }
        if verbatim_decision(&item.text, source)
            && !super::rules::reversal_signal(source)
            && !cancelled_after(turn_idx, &eval.context, &topic, utterances)
        {
            let source_turns = merge_source_turns(&[turn_idx], &eval.source_turns, utterances);
            return Some(SummaryItem {
                text: item.text.clone(),
                role: item.role,
                task: None,
                source_turns,
            });
        }
    }

    let citations: Vec<usize> = item
        .evidence
        .iter()
        .copied()
        .filter(|&i| i < utterances.len() && !utterances[i].text.trim().is_empty())
        .collect();
    let mut ref_windows: Vec<Vec<usize>> = Vec::new();
    if !citations.is_empty() {
        ref_windows.push(citations.clone());
    }
    for &turn_idx in &ordered {
        if let Some(prev) = turn_idx.checked_sub(1) {
            if !utterances[prev].text.trim().is_empty() {
                ref_windows.push(vec![prev, turn_idx]);
            }
        }
        ref_windows.push(vec![turn_idx]);
    }

    for refs in ref_windows {
        let combined: String = refs
            .iter()
            .map(|&i| utterances[i].text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let norm = text::normalize(&combined);
        if !numbers_supported(&item.text, &combined)
            || !hard_facts_supported(&item.text, known, &norm)
            || topic.is_disjoint(&text::stem_set(&combined))
        {
            continue;
        }
        if confirmed_decision(&eval.context, &refs, &topic, utterances) {
            let source_turns = merge_source_turns(&refs, &eval.source_turns, utterances);
            return Some(SummaryItem {
                text: item.text.clone(),
                role: item.role,
                task: None,
                source_turns,
            });
        }
    }

    None
}

fn cancelled_after(
    turn_idx: usize,
    context: &std::collections::BTreeSet<usize>,
    topic: &HashSet<String>,
    utterances: &[Utterance],
) -> bool {
    let relates = |t: &str| !topic.is_disjoint(&text::stem_set(t));
    context.range(turn_idx + 1..).any(|&later| {
        let update = &utterances[later].text;
        super::rules::decision_rejected(update)
            && (relates(update)
                || (later == turn_idx + 1
                    && matches!(
                        text::normalize(update).as_str(),
                        "отменяем"
                            | "нет отменяем"
                            | "не принимаем"
                            | "не будем"
                            | "cancelled"
                            | "canceled"
                    )))
    })
}

fn verify_task(
    item: &ParsedItem,
    eval: &ItemEval,
    utterances: &[Utterance],
    stems: &[HashSet<String>],
    known: &[String],
) -> Option<SummaryItem> {
    if utterances.is_empty() || eval.candidates.is_empty() || cues::task_rejected(&item.text) {
        return None;
    }
    let item_stems = text::stem_set(&item.text);
    let ordered = prioritized_turns(eval, &item_stems, stems);

    for turn_idx in ordered {
        if item_stems.is_disjoint(&stems[turn_idx]) {
            continue;
        }
        if let Some(verified) = direct_task(item, &utterances[turn_idx], known) {
            let source_turns = merge_source_turns(&[turn_idx], &eval.source_turns, utterances);
            return Some(SummaryItem {
                source_turns,
                ..verified
            });
        }
    }
    None
}

fn prioritized_turns(
    eval: &ItemEval,
    topic: &HashSet<String>,
    stems: &[HashSet<String>],
) -> Vec<usize> {
    let mut turns = eval.candidates.clone();
    turns.sort_unstable_by(|&a, &b| {
        let prob_a = eval.turn_probs.get(&a).copied().unwrap_or(0.0);
        let prob_b = eval.turn_probs.get(&b).copied().unwrap_or(0.0);
        let ov_a = topic.intersection(&stems[a]).count();
        let ov_b = topic.intersection(&stems[b]).count();
        prob_b
            .total_cmp(&prob_a)
            .then_with(|| ov_b.cmp(&ov_a))
            .then_with(|| a.cmp(&b))
    });
    turns
}

fn direct_task(item: &ParsedItem, turn: &Utterance, known: &[String]) -> Option<SummaryItem> {
    let source = &turn.text;
    let normalized = text::normalize(source);
    let item_stems = text::stem_set(&item.text);
    let common = item_stems.intersection(&text::stem_set(source)).count();
    if common == 0
        || !numbers_supported(&item.text, source)
        || !hard_facts_supported(&item.text, known, &normalized)
        || cues::task_negated(source)
        || cues::task_rejected(&item.text)
        || cues::question_line(source)
    {
        return None;
    }

    let kind = extract::task_kind(source, &normalized, known).or_else(|| {
        clause_task_kind(source, known).or_else(|| {
            cues::task_cue(source)
                .then_some(TaskKind::Explicit)
                .filter(|_| !cues::task_rejected(source) && extract::explicit_action(source))
        })
    })?;

    let assignee = extract::assignee_for(source, None, Some(&turn.speaker), known, kind);
    let due = deadline::find_in_text(source).map(|hit| hit.phrase);
    Some(SummaryItem {
        text: item.text.clone(),
        role: item.role,
        task: Some(task_meta(assignee, due)),
        source_turns: Vec::new(),
    })
}

fn clause_task_kind(source: &str, known: &[String]) -> Option<TaskKind> {
    source
        .split(['.', '!', '?', ';', ','])
        .map(str::trim)
        .filter(|clause| !clause.is_empty() && !cues::task_rejected(clause))
        .find_map(|clause| {
            let clause_norm = text::normalize(clause);
            extract::task_kind(clause, &clause_norm, known).or_else(|| {
                (cues::task_cue(clause) && extract::explicit_action(clause))
                    .then_some(TaskKind::Explicit)
            })
        })
}

fn task_meta(assignee: Option<String>, deadline: Option<String>) -> TaskMeta {
    let deadline_source = if deadline.is_some() {
        DeadlineSource::Extracted
    } else {
        DeadlineSource::Model
    };
    TaskMeta {
        assignee,
        deadline,
        deadline_source,
    }
}

fn merge_source_turns(
    confirmed: &[usize],
    suggested: &[usize],
    utterances: &[Utterance],
) -> Vec<usize> {
    let mut out = Vec::with_capacity(MAX_SOURCE_TURNS);
    for &idx in confirmed.iter().chain(suggested.iter()) {
        if out.len() >= MAX_SOURCE_TURNS {
            break;
        }
        if idx < utterances.len() && !utterances[idx].text.trim().is_empty() && !out.contains(&idx)
        {
            out.push(idx);
        }
    }
    out.sort_unstable();
    out
}

fn numbers_supported(item: &str, source: &str) -> bool {
    static NUMBERS: OnceLock<Regex> = OnceLock::new();
    let re =
        NUMBERS.get_or_init(|| Regex::new(r"[+-]?\d+(?:[.,:/-]\d+)*\s*%?").expect("number regex"));
    let numbers: HashSet<_> = re
        .find_iter(source)
        .map(|m| m.as_str().trim().replace(',', "."))
        .collect();
    re.find_iter(item)
        .all(|m| numbers.contains(&m.as_str().trim().replace(',', ".")))
}
