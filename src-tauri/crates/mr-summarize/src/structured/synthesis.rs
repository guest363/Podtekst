use crate::preset::{Detail, Preset, SectionRole, SectionSpec};
use crate::prompt::{
    append_speakers, data_block, new_nonce, sanitize_data, sanitize_field, Prompt,
};
use crate::text::{Language, Utterance};

use super::parse_map::clip_chars;
use super::reconcile::{EventKind, ReconciledEvent, ReconciledPlan};

const MAX_STAGE3_EVENTS: usize = 64;

/// Строит промпт Call 3A (синтез решений и задач) со ссылками `"E00".."E95"`.
pub fn build_synthesis_call_a(
    preset: &Preset,
    plan: &ReconciledPlan,
    utterances: &[Utterance],
    language: Language,
) -> Option<Prompt> {
    let has_action = preset
        .sections
        .iter()
        .any(|s| matches!(s.role, SectionRole::Decision | SectionRole::Task));
    if !has_action {
        return None;
    }
    let en = language == Language::En;
    let nonce = new_nonce(utterances);
    let system = if en {
        "Synthesize confirmed decisions and assigned/committed tasks strictly into JSON from the ### decisions and ### tasks E-event groups below. \
         Cover all parts Q1-Q4 evenly without picking only early events. Keep each item to 1 short sentence (<=25 words) and 1 atomic thought; \
         NEVER merge two distinct events into one decision or task. Keep proposals out of decisions and conditional readiness out of tasks. \
         Preserve conditions verbatim in condition. Set who ONLY from assignee (NEVER from speaker), and due ONLY verbatim from due (never \"now\"). \
         Use exact event_refs like [\"E00\"]. Leave arrays empty if none are grounded."
    } else {
        "Синтезируй подтверждённые решения и принятые задачи строго в JSON по группам E-событий (### decisions и ### tasks). \
         Охвати все части встречи Q1–Q4 равномерно, не забирая только начало. Пиши по 1 короткому предложению до 25 слов на пункт (1 мысль на пункт); \
         НИКОГДА не склеивай два разных события в одно решение или задачу. Непринятые идеи в решения и условную готовность в задачи не включай. \
         Оговорки и условия переноси в condition. Поле who заполняй ТОЛЬКО из «исполнитель» (НИКОГДА из «автор»), а due — ТОЛЬКО дословно из «срок» (не пиши «сейчас»). \
         Ссылайся строго через event_refs вроде [\"E00\"]. Если подтверждений нет — оставь массив пустым."
    }
    .to_owned();

    let mut user = String::new();
    append_section_list(
        &mut user,
        preset
            .sections
            .iter()
            .filter(|s| matches!(s.role, SectionRole::Decision | SectionRole::Task)),
        en,
    );
    append_speakers(&mut user, utterances, language);
    let decisions_raw: Vec<&ReconciledEvent> = plan
        .events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::Agreed | EventKind::ConditionalAgreement))
        .collect();
    let tasks_raw: Vec<&ReconciledEvent> = plan
        .events
        .iter()
        .filter(|e| e.kind == EventKind::Task)
        .collect();
    // Балансируем события по Q1..Q4 внутри каждой группы и делим бюджет 64 поровну с переливом.
    let mut dec_pool = interleave_by_quarter(&decisions_raw);
    let mut task_pool = interleave_by_quarter(&tasks_raw);
    let dec_cap = if task_pool.len() < MAX_STAGE3_EVENTS / 2 {
        MAX_STAGE3_EVENTS - task_pool.len()
    } else {
        MAX_STAGE3_EVENTS / 2
    };
    dec_pool.truncate(dec_cap);
    task_pool.truncate(MAX_STAGE3_EVENTS.saturating_sub(dec_pool.len()));

    let mut events_block = String::new();
    if !dec_pool.is_empty() {
        events_block.push_str("### decisions\n");
        events_block.push_str(&format_events_for_prompt(&dec_pool, en));
    }
    if !task_pool.is_empty() {
        if !events_block.is_empty() {
            events_block.push('\n');
        }
        events_block.push_str("### tasks\n");
        events_block.push_str(&format_events_for_prompt(&task_pool, en));
    }
    if events_block.is_empty() {
        let all: Vec<&ReconciledEvent> = plan
            .events
            .iter()
            .filter(|e| {
                !matches!(
                    e.kind,
                    EventKind::ExternalExample
                        | EventKind::ExistingStatus
                        | EventKind::WishOrComplaint
                        | EventKind::Cancelled
                )
            })
            .collect();
        let mut fallback = interleave_by_quarter(&all);
        fallback.truncate(MAX_STAGE3_EVENTS);
        events_block.push_str("### events\n");
        events_block.push_str(&format_events_for_prompt(&fallback, en));
    }
    user.push_str(&data_block(&nonce, events_block.trim_end()));
    Some(Prompt {
        system,
        user,
        nonce,
        prompt_version: preset.prompt_version.clone().into_owned(),
    })
}

/// Строит промпт Call 3B (синтез обзорных и статусных разделов) с охватом Q1–Q4.
pub fn build_synthesis_call_b(
    preset: &Preset,
    plan: &ReconciledPlan,
    utterances: &[Utterance],
    language: Language,
    detail: Detail,
) -> Option<Prompt> {
    let narrative_secs: Vec<&SectionSpec> = preset
        .sections
        .iter()
        .filter(|s| matches!(s.role, SectionRole::Plain | SectionRole::Status))
        .collect();
    if narrative_secs.is_empty() {
        return None;
    }
    let en = language == Language::En;
    let nonce = new_nonce(utterances);
    let cap_hint = match detail {
        Detail::Short => 3,
        Detail::Normal => 6,
        Detail::Long => 9,
    };
    let system = if en {
        "Synthesize each requested narrative/status section strictly into JSON using the E-events below. \
         Cover beginning, middle, and end (Q1-Q4) evenly without focusing only on one part. \
         Keep proposals labeled as proposals (never facts), respect each section's purpose, and cite event_refs like [\"E00\"]. \
         Never output internal labels like \"Part 1\", \"Q1\", or \"[E00]\" inside item text."
    } else {
        "Синтезируй описательные и статусные разделы строго в JSON по списку E-событий. \
         Охвати начало, середину и конец записи (Q1–Q4) равномерно. Предложения подавай как предложения (не как решения), \
         учитывай назначение каждого раздела и указывай event_refs вроде [\"E00\"]. \
         Никогда не пиши в тексте пунктов «Часть N», «Q1–Q4» или «[E00]»."
    }
    .to_owned();

    let mut user = String::new();
    append_section_list(&mut user, narrative_secs.into_iter(), en);
    if en {
        user.push_str(&format!(
            "Target up to {cap_hint} concise bullets per section from grounded events.\n"
        ));
    } else {
        user.push_str(&format!(
            "Собирай до {cap_hint} ёмких пунктов на раздел с опорой на события.\n"
        ));
    }
    append_speakers(&mut user, utterances, language);
    let has_action_sections = preset
        .sections
        .iter()
        .any(|s| matches!(s.role, SectionRole::Decision | SectionRole::Task));
    let primary_core: Vec<&ReconciledEvent> = plan
        .events
        .iter()
        .filter(|e| {
            matches!(
                e.kind,
                EventKind::RiskOrBlocker
                    | EventKind::FactOrStatus
                    | EventKind::Question
                    | EventKind::Proposal
            )
        })
        .collect();
    let secondary_narrative: Vec<&ReconciledEvent> = plan
        .events
        .iter()
        .filter(|e| {
            matches!(
                e.kind,
                EventKind::ExistingStatus | EventKind::WishOrComplaint
            ) || (!has_action_sections && e.kind == EventKind::ExternalExample)
        })
        .collect();
    let outcomes: Vec<&ReconciledEvent> = plan
        .events
        .iter()
        .filter(|e| {
            matches!(
                e.kind,
                EventKind::Agreed | EventKind::ConditionalAgreement | EventKind::Task
            )
        })
        .collect();
    let mut pool = interleave_by_quarter(&primary_core);
    let secondary_rem = MAX_STAGE3_EVENTS.saturating_sub(pool.len());
    if secondary_rem > 0 {
        let mut sec_events = interleave_by_quarter(&secondary_narrative);
        sec_events.truncate(secondary_rem);
        pool.extend(sec_events);
    }
    let rem = MAX_STAGE3_EVENTS.saturating_sub(pool.len());
    if rem > 0 {
        let mut extra = interleave_by_quarter(&outcomes);
        extra.truncate(rem);
        pool.extend(extra);
    }
    pool.truncate(MAX_STAGE3_EVENTS);
    let events_block = format_events_for_prompt(&pool, en);
    user.push_str(&data_block(&nonce, &events_block));
    Some(Prompt {
        system,
        user,
        nonce,
        prompt_version: preset.prompt_version.clone().into_owned(),
    })
}

fn interleave_by_quarter<'a>(events: &[&'a ReconciledEvent]) -> Vec<&'a ReconciledEvent> {
    let mut by_q: [Vec<&'a ReconciledEvent>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for &ev in events {
        by_q[ev.quarter.min(3)].push(ev);
    }
    let mut out = Vec::with_capacity(events.len());
    let mut idx = 0usize;
    loop {
        let mut added = false;
        for q_list in &by_q {
            if let Some(&ev) = q_list.get(idx) {
                out.push(ev);
                added = true;
            }
        }
        if !added {
            break;
        }
        idx += 1;
    }
    out
}

fn append_section_list<'a>(
    out: &mut String,
    sections: impl Iterator<Item = &'a SectionSpec>,
    en: bool,
) {
    out.push_str(if en {
        "Target sections:\n"
    } else {
        "Целевые разделы:\n"
    });
    for s in sections {
        let title = if en {
            s.title_en.as_ref()
        } else {
            s.title_ru.as_ref()
        };
        out.push_str(&format!(
            "- {} (\"{}\", {}): {}\n",
            s.id,
            sanitize_field(title),
            s.role.as_str(),
            sanitize_field(&s.hint)
        ));
    }
}

fn format_events_for_prompt(events: &[&ReconciledEvent], en: bool) -> String {
    let mut out = String::new();
    for ev in events {
        let kind = if en {
            ev.kind.label_en()
        } else {
            ev.kind.label_ru()
        };
        out.push_str(&format!(
            "[{}] ({}, section={}, Q{}) {}",
            ev.event_id,
            kind,
            ev.section_id,
            ev.quarter + 1,
            sanitize_data(&clip_chars(&ev.summary, 220))
        ));
        if let Some(ref cond) = ev.condition {
            let lbl = if en { "condition" } else { "условие" };
            out.push_str(&format!(" | {lbl}: {}", sanitize_data(cond)));
        }
        if let Some(ref spk) = ev.speaker {
            let lbl = if en { "speaker" } else { "автор" };
            out.push_str(&format!(" | {lbl}: {}", sanitize_data(spk)));
        }
        if let Some(ref who) = ev.assignee {
            let lbl = if en {
                "assignee"
            } else {
                "исполнитель"
            };
            out.push_str(&format!(" | {lbl}: {}", sanitize_data(who)));
        }
        if let Some(ref due) = ev.due {
            let lbl = if en { "due" } else { "срок" };
            out.push_str(&format!(" | {lbl}: {}", sanitize_data(due)));
        }
        out.push('\n');
    }
    out
}
