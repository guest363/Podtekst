use std::collections::{BTreeSet, HashMap, HashSet};

use crate::preset::Preset;
use crate::text::{self, Transcript, Utterance};
use crate::{cues, deadline, extract, noise};

pub use super::parse_map::{EventKind, MapEvent, ReconciledEvent, ReconciledPlan};
use super::synthesis_parse::valid_section_id;

pub const MAX_RECONCILED_EVENTS: usize = 96;

fn joined_turn_text(turns: &[usize], utterances: &[Utterance]) -> String {
    turns
        .iter()
        .filter_map(|&i| utterances.get(i).map(|u| u.text.as_str()))
        .collect::<Vec<_>>()
        .join(" ")
}

fn any_turn_has_phrase(turns: &[usize], utterances: &[Utterance], phrases: &[&str]) -> bool {
    turns.iter().filter_map(|&i| utterances.get(i)).any(|u| {
        let n = text::normalize(&u.text);
        phrases
            .iter()
            .any(|p| text::contains_phrase_normalized(&n, p))
    })
}

fn has_reversal(turns: &[usize], utterances: &[Utterance]) -> bool {
    // Оставляем только однозначные маркеры отмены; «не будем»/«не делаем» бывают в позитивных правилах.
    any_turn_has_phrase(
        turns,
        utterances,
        &[
            "отменили",
            "отменяем",
            "отменено",
            "передумали",
            "отказываемся",
            "не принято",
            "cancelled",
            "canceled",
        ],
    )
}

fn has_unagreed_marker(turns: &[usize], utterances: &[Utterance]) -> bool {
    // «не будем»/«не делаем»/«не принимаем» встречаются в согласованных правилах и запретах,
    // поэтому здесь отсекаем только явные маркеры отсутствия согласия или отмены.
    any_turn_has_phrase(
        turns,
        utterances,
        &[
            "отменили",
            "отменяем",
            "отменено",
            "отменяется",
            "не приняли",
            "не принято",
            "не решили",
            "не согласовали",
            "not agreed",
            "not approved",
            "not decided",
            "called off",
            "cancelled",
            "canceled",
        ],
    )
}

fn has_already_active_followup(turns: &[usize], utterances: &[Utterance]) -> bool {
    let Some(&last) = turns.last() else {
        return false;
    };
    const PHRASES: &[&str] = &[
        "она и так",
        "она и стоит",
        "уже стоит",
        "и так стоит",
        "already set",
        "already in place",
    ];
    // Самопоправка бывает уже внутри turns, поэтому одного хвоста [last + 1, last + 2] недостаточно.
    any_turn_has_phrase(turns, utterances, PHRASES)
        || any_turn_has_phrase(&[last + 1, last + 2], utterances, PHRASES)
}

fn has_conditional_readiness(summary: &str, turn_text: &str) -> bool {
    for src in [summary, turn_text] {
        let n = text::normalize(src);
        if ["только если", "при условии что", "only if"]
            .iter()
            .any(|p| text::contains_phrase_normalized(&n, p))
            || text::contains_prefix_phrase_normalized(&n, "если налад")
        {
            return true;
        }
    }
    false
}

fn has_explicit_approval(summary: &str, turns: &[usize], utterances: &[Utterance]) -> bool {
    let in_turns = turns.iter().any(|&idx| {
        utterances
            .get(idx)
            .is_some_and(|u| cues::decision_cue(&u.text) && !has_reversal(&[idx], utterances))
    });
    in_turns || has_followup_approval(summary, turns, utterances)
}

fn has_followup_approval(summary: &str, turns: &[usize], utterances: &[Utterance]) -> bool {
    let Some(&last) = turns.last() else {
        return false;
    };
    let speaker_before = utterances
        .get(last)
        .map(|u| u.speaker.as_str())
        .unwrap_or("");
    let topic_stems = text::stem_set(summary);
    // Короткая перебивка второго участника не должна отрезать подтверждение через одну реплику.
    for offset in [1usize, 2] {
        let Some(next) = utterances.get(last + offset) else {
            continue;
        };
        if next.speaker == speaker_before && !extract::is_placeholder_name(speaker_before) {
            continue;
        }
        let short_explicit = noise::is_assent(&next.text)
            && matches!(
                text::normalize(&next.text).as_str(),
                "согласен" | "согласна" | "договорились" | "принято" | "agreed"
            );
        // Следующая полная реплика подтверждает предложение только при совпадении темы.
        let topical = cues::decision_cue(&next.text)
            && !has_reversal(&[last + offset], utterances)
            && !topic_stems.is_disjoint(&text::stem_set(&next.text));
        if short_explicit || topical {
            return true;
        }
    }
    false
}

/// Этап 2: очистка отменённых идей, разделение предложений от договорённостей,
/// сохранение условий, дедупликация между чанками и балансировка четвертей Q1–Q4.
pub fn reconcile_map_events(
    events: Vec<MapEvent>,
    transcript: &Transcript,
    preset: &Preset,
) -> ReconciledPlan {
    let utterances = &transcript.utterances;
    let total_turns = utterances.len().max(1);
    let known = extract::speaker_names(utterances);
    let (normalized, cancelled, reverted, mut cancelled_events) =
        gate_and_validate_events(events, utterances, &known);

    let mut deduped: Vec<(MapEvent, HashSet<String>)> = Vec::new();
    let live = drop_resolved_questions(
        drop_cancelled(
            normalized,
            &cancelled,
            &reverted,
            &mut cancelled_events,
            utterances,
        ),
        utterances,
    );
    for ev in live {
        let ev_stems = text::stem_set(&ev.summary);
        if let Some((prev, _)) = deduped.iter_mut().find(|(prev, prev_stems)| {
            same_role_family(prev.kind, ev.kind)
                && (prev.chunk_index.abs_diff(ev.chunk_index) <= 1
                    || ev.turns.iter().any(|t| prev.turns.contains(t)))
                && same_numbers(&prev.summary, &ev.summary)
                && stems_similar(prev_stems, &ev_stems)
        }) {
            merge_duplicate(prev, ev);
        } else {
            deduped.push((ev, ev_stems));
        }
    }

    let selected = balance_quarters(deduped.into_iter().map(|(ev, _)| ev).collect(), total_turns);
    let mut events_out = Vec::with_capacity(selected.len());
    let mut by_id = HashMap::with_capacity(selected.len());
    for (idx, (quarter, ev)) in selected.into_iter().enumerate() {
        let event_id = format!("E{idx:02}");
        let section_id = valid_section_id(ev.section_id.as_deref(), ev.kind, preset);
        by_id.insert(event_id.clone(), idx);
        events_out.push(ReconciledEvent {
            event_id,
            chunk_index: ev.chunk_index,
            quarter,
            kind: ev.kind,
            section_id,
            summary: ev.summary,
            speaker: ev.speaker,
            assignee: ev.assignee,
            due: ev.due,
            condition: ev.condition,
            turns: ev.turns,
        });
    }
    let mut cancelled_out: Vec<ReconciledEvent> = cancelled_events
        .into_iter()
        .take(12)
        .enumerate()
        .map(|(idx, ev)| {
            let first_turn = ev.turns.first().copied().unwrap_or(0);
            ReconciledEvent {
                event_id: format!("X{idx:02}"),
                chunk_index: ev.chunk_index,
                quarter: (first_turn.saturating_mul(4) / total_turns).min(3),
                kind: EventKind::Cancelled,
                section_id: String::new(),
                summary: ev.summary,
                speaker: ev.speaker,
                assignee: None,
                due: None,
                condition: None,
                turns: ev.turns,
            }
        })
        .collect();
    cancelled_out.sort_by_key(|ev| ev.turns.first().copied().unwrap_or(0));
    ReconciledPlan {
        events: events_out,
        cancelled: cancelled_out,
        by_id,
    }
}

#[allow(clippy::type_complexity)]
fn gate_and_validate_events(
    events: Vec<MapEvent>,
    utterances: &[Utterance],
    known: &[String],
) -> (
    Vec<MapEvent>,
    Vec<(usize, HashSet<String>)>,
    Vec<(usize, HashSet<String>)>,
    Vec<MapEvent>,
) {
    let mut normalized = Vec::with_capacity(events.len());
    let mut cancelled = Vec::new();
    let mut reverted = Vec::new();
    let mut cancelled_events = Vec::new();
    for mut ev in events {
        if ev.kind == EventKind::Cancelled
            || (matches!(
                ev.kind,
                EventKind::Agreed
                    | EventKind::ConditionalAgreement
                    | EventKind::Proposal
                    | EventKind::Task
            ) && has_reversal(&ev.turns, utterances)
                && !has_explicit_approval(&ev.summary, &ev.turns, utterances))
        {
            ev.kind = EventKind::Cancelled;
            let max_turn = ev.turns.iter().copied().max().unwrap_or(0);
            let mut stems = text::stem_set(&ev.summary);
            stems.extend(text::stem_set(&joined_turn_text(&ev.turns, utterances)));
            cancelled.push((max_turn, stems));
            cancelled_events.push(ev);
            continue;
        }
        let turn_text = joined_turn_text(&ev.turns, utterances);
        if crate::grounding::status_quo_revert(&ev.summary)
            || crate::grounding::status_quo_revert(&turn_text)
        {
            let max_turn = ev.turns.iter().copied().max().unwrap_or(0);
            let mut stems = text::stem_set(&ev.summary);
            stems.extend(text::stem_set(&turn_text));
            reverted.push((max_turn, stems));
        }
        let promoted_from_proposal = ev.kind == EventKind::Proposal
            && has_followup_approval(&ev.summary, &ev.turns, utterances);
        if promoted_from_proposal {
            ev.kind = if ev.condition.is_some() {
                EventKind::ConditionalAgreement
            } else {
                EventKind::Agreed
            };
        }
        if matches!(ev.kind, EventKind::Agreed | EventKind::ConditionalAgreement) {
            if let Some(ref cond) = ev.condition {
                let turn_speakers: Vec<&str> = ev
                    .turns
                    .iter()
                    .filter_map(|&i| utterances.get(i).map(|u| u.speaker.as_str()))
                    .collect();
                if !crate::grounding::condition_supported(cond, &turn_text, &turn_speakers) {
                    ev.condition = None;
                    if ev.kind == EventKind::ConditionalAgreement {
                        ev.kind = EventKind::Agreed;
                    }
                }
            }
            if has_already_active_followup(&ev.turns, utterances) {
                ev.kind = EventKind::ExistingStatus;
                ev.condition = None;
                ev.section_id = None;
            } else if super::parse_map::is_non_decision_statement(&ev.summary) {
                ev.kind = if super::parse_map::is_open_uncertainty(&ev.summary) {
                    EventKind::Question
                } else {
                    EventKind::ExistingStatus
                };
                ev.condition = None;
                ev.section_id = None;
            } else if !promoted_from_proposal
                && has_unagreed_marker(&ev.turns, utterances)
                && !has_explicit_approval(&ev.summary, &ev.turns, utterances)
            {
                // Отклонённая идея без явного подтверждения переводится в обсуждаемые предложения.
                ev.kind = EventKind::Proposal;
                ev.section_id = None;
            }
        }
        if ev.kind == EventKind::Agreed && ev.condition.is_some() {
            ev.kind = EventKind::ConditionalAgreement;
        }
        if ev.kind == EventKind::Task
            && !validate_task_event(&mut ev, &turn_text, utterances, known)
        {
            continue;
        }
        normalized.push(ev);
    }
    (normalized, cancelled, reverted, cancelled_events)
}

fn validate_task_event(
    ev: &mut MapEvent,
    turn_text: &str,
    utterances: &[Utterance],
    known: &[String],
) -> bool {
    if has_already_active_followup(&ev.turns, utterances) {
        // Самопоправка в следующей реплике («она и стоит») переводит мнимую задачу в текущий статус.
        ev.kind = EventKind::ExistingStatus;
        ev.assignee = None;
        ev.due = None;
        ev.section_id = None;
        return true;
    }
    if has_conditional_readiness(&ev.summary, turn_text) {
        // Готовность «только если» без принятого обязательства уходит в обсуждение, а не в задачи.
        ev.kind = EventKind::Proposal;
        ev.assignee = None;
        ev.due = None;
        ev.section_id = None;
        return true;
    }
    if ev.due.as_deref().is_some_and(|due| {
        !deadline::is_temporal_deadline(due)
            || (!turn_text.is_empty() && deadline::is_document_date_in_text(turn_text, due))
    }) {
        ev.due = None;
    }
    let mut scope_turns = ev.turns.clone();
    if let Some(prev) = ev.turns.first().and_then(|t| t.checked_sub(1)) {
        if let Some(pu) = utterances.get(prev) {
            if !text::stem_set(&ev.summary).is_disjoint(&text::stem_set(&pu.text)) {
                scope_turns.insert(0, prev);
            }
        }
    }
    let scope_text = joined_turn_text(&scope_turns, utterances);
    let turn_speakers: Vec<&str> = scope_turns
        .iter()
        .filter_map(|&i| utterances.get(i).map(|u| u.speaker.as_str()))
        .collect();
    if let Some(ref assignee) = ev.assignee {
        ev.assignee =
            extract::validate_assignee_in_window(assignee, &scope_text, &turn_speakers, known);
    }
    if extract::is_degenerate_task_text(&ev.summary, ev.assignee.as_deref(), &turn_speakers) {
        return false;
    }
    true
}

fn answered_in_next_turn(ev: &MapEvent, utterances: &[Utterance]) -> bool {
    let Some(&last) = ev.turns.iter().max() else {
        return false;
    };
    let Some(ask) = utterances.get(last) else {
        return false;
    };
    let Some(reply) = utterances.get(last + 1) else {
        return false;
    };
    if reply.speaker == ask.speaker && !extract::is_placeholder_name(&ask.speaker) {
        return false;
    }
    let rn = text::normalize(&reply.text);
    let words: Vec<&str> = rn.split_whitespace().collect();
    if words.is_empty()
        || words.len() > 5
        || ["не знаю", "не решили", "неясно", "открыт"]
            .iter()
            .any(|m| text::contains_phrase_normalized(&rn, m))
    {
        return false;
    }
    let has_neg_close = words
        .iter()
        .any(|&w| w == "нет" || w.starts_with("исчерпан"));
    if !has_neg_close {
        return false;
    }
    let mut q_stems = text::stem_set(&ev.summary);
    q_stems.extend(text::stem_set(&ask.text));
    !q_stems.is_disjoint(&text::stem_set(&reply.text))
}

fn drop_resolved_questions(events: Vec<MapEvent>, utterances: &[Utterance]) -> Vec<MapEvent> {
    let resolved: Vec<(usize, HashSet<String>)> = events
        .iter()
        .filter(|ev| {
            matches!(
                ev.kind,
                EventKind::Agreed
                    | EventKind::ConditionalAgreement
                    | EventKind::ExistingStatus
                    | EventKind::Task
            )
        })
        .map(|ev| {
            (
                ev.turns.iter().copied().max().unwrap_or(0),
                text::stem_set(&ev.summary),
            )
        })
        .collect();
    events
        .into_iter()
        .filter(|ev| {
            if ev.kind == EventKind::Question && answered_in_next_turn(ev, utterances) {
                return false;
            }
            if !matches!(ev.kind, EventKind::Question | EventKind::Proposal) {
                return true;
            }
            let ev_stems = text::stem_set(&ev.summary);
            let ev_turn = ev.turns.iter().copied().max().unwrap_or(0);
            !resolved.iter().any(|(res_turn, res_stems)| {
                *res_turn > ev_turn && ev_stems.intersection(res_stems).count() >= 2
            })
        })
        .collect()
}

fn drop_cancelled(
    events: Vec<MapEvent>,
    cancelled: &[(usize, HashSet<String>)],
    reverted: &[(usize, HashSet<String>)],
    cancelled_events: &mut Vec<MapEvent>,
    utterances: &[Utterance],
) -> Vec<MapEvent> {
    let mut live = Vec::with_capacity(events.len());
    for mut ev in events {
        if matches!(
            ev.kind,
            EventKind::Agreed | EventKind::ConditionalAgreement | EventKind::Proposal
        ) {
            let mut ev_stems = text::stem_set(&ev.summary);
            ev_stems.extend(text::stem_set(&joined_turn_text(&ev.turns, utterances)));
            let ev_turn = ev.turns.iter().copied().max().unwrap_or(0);
            let is_cancelled = cancelled.iter().any(|(c_turn, c_stems)| {
                *c_turn >= ev_turn && ev_stems.intersection(c_stems).count() >= 2
            }) || reverted.iter().any(|(r_turn, r_stems)| {
                *r_turn > ev_turn && ev_stems.intersection(r_stems).count() >= 2
            });
            if is_cancelled {
                ev.kind = EventKind::Cancelled;
                cancelled_events.push(ev);
                continue;
            }
        }
        live.push(ev);
    }
    live
}

fn merge_duplicate(existing: &mut MapEvent, ev: MapEvent) {
    let mut merged: BTreeSet<usize> = existing.turns.iter().copied().collect();
    merged.extend(ev.turns);
    existing.turns = merged.into_iter().take(4).collect();
    if existing.kind == EventKind::Proposal
        && matches!(ev.kind, EventKind::Agreed | EventKind::ConditionalAgreement)
    {
        existing.kind = ev.kind;
        if existing.section_id.is_none() {
            existing.section_id = ev.section_id;
        }
    }
    if existing.speaker.is_none() {
        existing.speaker = ev.speaker;
    }
    if existing.assignee.is_none() && existing.kind == EventKind::Task {
        existing.assignee = ev.assignee;
    }
    if existing.due.is_none() {
        existing.due = ev.due;
    }
    if existing.condition.is_none() {
        existing.condition = ev.condition;
        if existing.kind == EventKind::Agreed && existing.condition.is_some() {
            existing.kind = EventKind::ConditionalAgreement;
        }
    }
}

fn balance_quarters(deduped: Vec<MapEvent>, total_turns: usize) -> Vec<(usize, MapEvent)> {
    let mut by_q: [Vec<MapEvent>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for ev in deduped {
        let first_turn = ev.turns.first().copied().unwrap_or(0);
        let q = (first_turn.saturating_mul(4) / total_turns).min(3);
        by_q[q].push(ev);
    }
    // При усечении до MAX_RECONCILED_EVENTS решения и задачи не должны вытесняться шумом и жалобами.
    let kind_priority = |kind: EventKind| -> u8 {
        match kind {
            EventKind::Agreed | EventKind::ConditionalAgreement | EventKind::Task => 0,
            EventKind::RiskOrBlocker
            | EventKind::Question
            | EventKind::FactOrStatus
            | EventKind::ExistingStatus => 1,
            EventKind::Proposal => 2,
            EventKind::WishOrComplaint | EventKind::ExternalExample => 3,
            EventKind::Cancelled => 4,
        }
    };
    for q_events in &mut by_q {
        q_events.sort_by_key(|ev| {
            (
                kind_priority(ev.kind),
                ev.turns.first().copied().unwrap_or(0),
            )
        });
    }
    let mut selected = Vec::with_capacity(MAX_RECONCILED_EVENTS);
    let mut cursors = [0usize; 4];
    while selected.len() < MAX_RECONCILED_EVENTS {
        let mut progressed = false;
        for (q, q_events) in by_q.iter().enumerate() {
            if selected.len() >= MAX_RECONCILED_EVENTS {
                break;
            }
            if cursors[q] < q_events.len() {
                selected.push((q, q_events[cursors[q]].clone()));
                cursors[q] += 1;
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    selected.sort_by_key(|(_, ev)| ev.turns.first().copied().unwrap_or(0));
    selected
}

fn same_role_family(a: EventKind, b: EventKind) -> bool {
    use EventKind::*;
    matches!(
        (a, b),
        (Task, Task)
            | (Question, Question)
            | (RiskOrBlocker, RiskOrBlocker)
            | (FactOrStatus | ExistingStatus, FactOrStatus | ExistingStatus)
            | (ExternalExample, ExternalExample)
            | (WishOrComplaint, WishOrComplaint)
            | (
                Agreed | ConditionalAgreement | Proposal,
                Agreed | ConditionalAgreement | Proposal
            )
    )
}

fn same_numbers(a: &str, b: &str) -> bool {
    let nums = |s: &str| -> Vec<String> {
        s.split(|c: char| !c.is_ascii_digit())
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect()
    };
    nums(a) == nums(b)
}

fn stems_similar(a_stems: &HashSet<String>, b_stems: &HashSet<String>) -> bool {
    if a_stems.is_empty() || b_stems.is_empty() {
        return false;
    }
    let inter = a_stems.intersection(b_stems).count();
    let union = a_stems.union(b_stems).count();
    inter * 100 >= union * 55 || (inter >= 3 && inter * 2 >= a_stems.len().min(b_stems.len()))
}
