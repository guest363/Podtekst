use crate::preset::{Detail, Preset, ProtocolMode, SectionRole, SectionSpec};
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
    let mut system = if en {
        "Synthesize confirmed decisions and assigned/committed tasks strictly into compact JSON from the ### decisions and ### tasks E-event groups below. \
         Scan ALL parts Q1-Q4 from start to finish without stopping after Q1-Q2. Keep each item to 1 short sentence (<=25 words) and 1 atomic thought; \
         NEVER merge two distinct events into one item. Put confirmed team rules, routing policies, bans, group schedules, and conditional deals into decisions (preserving caveats verbatim in condition); \
         put concrete one-off personal commitments/assignments with an explicit owner into tasks (a team rule/conditional deal in decisions and a distinct personal action executing it in tasks may each appear in their own section without repeating identical wording). \
         Keep proposals out of decisions and conditional readiness out of tasks. Keep numbers, roles, and conditions literal from events. \
         Set who ONLY from assignee (NEVER from speaker), and due ONLY verbatim from due (never \"now\"). \
         Use exact event_refs like [\"E00\"]. Leave arrays empty if none are grounded."
    } else {
        "Синтезируй подтверждённые решения и принятые задачи строго в компактный JSON по группам E-событий (### decisions и ### tasks). \
         Просмотри ВСЕ части Q1–Q4 от начала до концовки, не останавливаясь на Q1–Q2. Пиши по 1 короткому предложению до 25 слов на пункт (1 мысль на пункт); \
         НИКОГДА не склеивай два разных события в один пункт. Относи командные правила, порядок маршрутизации, запреты, общие планы и условные сделки в decisions (оговорку переноси дословно в condition); \
         разовые личные обязательства и поручения с явным исполнителем — в tasks (договорённость в decisions и отдельное личное действие по ней в tasks могут быть в своих разделах без повторения одинаковой фразы). \
         Непринятые идеи в решения и условную готовность в задачи не включай. Сохраняй числа, роли и условия точно по событиям. \
         Поле who заполняй ТОЛЬКО из «исполнитель» (НИКОГДА из «автор»), а due — ТОЛЬКО дословно из «срок» (не пиши «сейчас»). \
         Ссылайся строго через event_refs вроде [\"E00\"]. Если подтверждений нет — оставь массив пустым."
    }
    .to_owned();
    append_preset_guidance(&mut system, preset, en, true);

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
    // Балансируем события по четвертям Q1..Q4 в хронологическом порядке и делим бюджет 64 с переливом.
    let dec_budget = if tasks_raw.len() < MAX_STAGE3_EVENTS / 2 {
        MAX_STAGE3_EVENTS - tasks_raw.len()
    } else {
        MAX_STAGE3_EVENTS / 2
    };
    let dec_pool = balanced_chronological(&decisions_raw, dec_budget);
    let task_pool =
        balanced_chronological(&tasks_raw, MAX_STAGE3_EVENTS.saturating_sub(dec_pool.len()));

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
        let fallback = balanced_chronological(&all, MAX_STAGE3_EVENTS);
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

/// Строит промпт Call 3B (синтез обзорных и статусных разделов) с группировкой
/// по секциям и хронологическим балансом четвертей Q1–Q4.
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
    let mut system = if en {
        "Synthesize each requested narrative/status section strictly into compact JSON from the grouped ### section E-events below. \
         Cover Q1, Q2, Q3, and Q4 evenly (1-2 key items per quarter in summary sections, 3-5 concrete unresolved questions/blockers in questions). \
         Each bullet MUST be 1 atomic thought (<=25 words, no ';' joining) backed by 1 event (or 2 tightly linked events from the SAME quarter); \
         NEVER stitch unrelated facts from different quarters into one bullet. Keep numbers, counts, roles, and causal reasons literal from the events (no mental arithmetic or invented motives). \
         Keep proposals labeled as proposals (never facts) and cite exact event_refs like [\"E00\"]. \
         Never output internal labels like \"Part 1\", \"Q1\", or \"[E00]\" inside item text."
    } else {
        "Синтезируй описательные и статусные разделы строго в компактный JSON по сгруппированным E-событиям ниже. \
         Охвати все 4 части (Q1, Q2, Q3, Q4) равномерно: по 1–2 ключевых тезиса на часть в обзоре и 3–5 конкретных нерешённых развилок/блокеров в вопросах. \
         Каждый пункт — 1 атомарная мысль (до 25 слов, без склейки через «;») по ОДНОМУ событию (или 2 тесно связанным из ОДНОЙ части); \
         НИКОГДА не склеивай разные факты из разных частей встречи в один пункт. Сохраняй числа, количество, роли и причины точно по событиям (не пересчитывай в уме и не додумывай мотивы). \
         Предложения подавай как предложения (не как решения) и указывай event_refs вроде [\"E00\"]. \
         Никогда не пиши в тексте пунктов «Часть N», «Q1–Q4» или «[E00]»."
    }
    .to_owned();
    append_preset_guidance(&mut system, preset, en, false);

    let mut user = String::new();
    append_section_list(&mut user, narrative_secs.iter().copied(), en);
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
    let mut events_block = String::new();
    let mut remaining_budget = MAX_STAGE3_EVENTS;
    let sec_count = narrative_secs.len().max(1);

    for (idx, sec) in narrative_secs.iter().enumerate() {
        let is_q = matches!(sec.id.as_ref(), "questions" | "open_topics");
        let per_sec_cap = if is_q {
            16.min(remaining_budget)
        } else {
            let secs_left = (sec_count - idx).max(1);
            (remaining_budget / secs_left).max(12).min(remaining_budget)
        };
        if per_sec_cap == 0 {
            break;
        }
        let mut pool = select_narrative_events(plan, sec.id.as_ref(), is_q, has_action_sections);
        if pool.is_empty() && !is_q {
            // Если чистых обзорных событий нет, используем согласованные итоги как фактуру для обзора.
            pool = plan
                .events
                .iter()
                .filter(|e| {
                    matches!(
                        e.kind,
                        EventKind::Agreed | EventKind::ConditionalAgreement | EventKind::Task
                    )
                })
                .collect();
        }
        let chosen = balanced_chronological(&pool, per_sec_cap);
        if chosen.is_empty() {
            continue;
        }
        remaining_budget = remaining_budget.saturating_sub(chosen.len());
        if !events_block.is_empty() {
            events_block.push('\n');
        }
        events_block.push_str(&format!("### {}\n", sec.id));
        events_block.push_str(&format_events_for_prompt(&chosen, en));
    }
    if events_block.is_empty() {
        let fallback: Vec<&ReconciledEvent> = plan.events.iter().collect();
        let chosen = balanced_chronological(&fallback, MAX_STAGE3_EVENTS);
        events_block.push_str(&format_events_for_prompt(&chosen, en));
    }
    user.push_str(&data_block(&nonce, events_block.trim_end()));
    Some(Prompt {
        system,
        user,
        nonce,
        prompt_version: preset.prompt_version.clone().into_owned(),
    })
}

fn select_narrative_events<'a>(
    plan: &'a ReconciledPlan,
    sec_id: &str,
    is_q: bool,
    has_action_sections: bool,
) -> Vec<&'a ReconciledEvent> {
    let mut matched: Vec<&ReconciledEvent> = plan
        .events
        .iter()
        .filter(|e| {
            if e.kind == EventKind::Cancelled {
                return false;
            }
            if has_action_sections && e.kind == EventKind::ExternalExample {
                return false;
            }
            if is_q {
                e.section_id == sec_id || e.kind == EventKind::Question
            } else {
                e.section_id == sec_id
            }
        })
        .collect();
    if is_q && matched.len() < 4 {
        for e in &plan.events {
            if matches!(e.kind, EventKind::RiskOrBlocker | EventKind::Proposal)
                && !matched.iter().any(|m| m.event_id == e.event_id)
            {
                matched.push(e);
            }
        }
    }
    // Внутри каждой четверти сначала идут риски/вопросы/факты, затем второстепенный фон.
    matched.sort_by_key(|e| {
        let prio = if is_q {
            match e.kind {
                EventKind::Question => 0u8,
                EventKind::RiskOrBlocker => 1,
                EventKind::Proposal => 2,
                _ => 3,
            }
        } else {
            match e.kind {
                EventKind::RiskOrBlocker => 0u8,
                EventKind::FactOrStatus => 1,
                EventKind::ExistingStatus => 2,
                EventKind::Proposal => 3,
                EventKind::WishOrComplaint => 4,
                _ => 5,
            }
        };
        (prio, e.turns.first().copied().unwrap_or(0))
    });
    matched
}

// Хронологический порядок после квотирования по четвертям не даёт модели склеивать события из разных частей встречи.
fn balanced_chronological<'a>(
    events: &[&'a ReconciledEvent],
    limit: usize,
) -> Vec<&'a ReconciledEvent> {
    if limit == 0 || events.is_empty() {
        return Vec::new();
    }
    let mut by_q: [Vec<&'a ReconciledEvent>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for &ev in events {
        by_q[ev.quarter.min(3)].push(ev);
    }
    let mut picked = Vec::with_capacity(events.len().min(limit));
    let mut idx = 0usize;
    while picked.len() < limit {
        let mut added = false;
        for q_list in &by_q {
            if picked.len() >= limit {
                break;
            }
            if let Some(&ev) = q_list.get(idx) {
                picked.push(ev);
                added = true;
            }
        }
        if !added {
            break;
        }
        idx += 1;
    }
    picked.sort_by_key(|ev| (ev.quarter, ev.turns.first().copied().unwrap_or(0)));
    picked
}

fn append_preset_guidance(out: &mut String, preset: &Preset, en: bool, is_action_call: bool) {
    let role = sanitize_field(&preset.role);
    if !role.is_empty() {
        out.push(' ');
        out.push_str(&role);
    }
    let domain = sanitize_field(&preset.domain);
    if !domain.is_empty() {
        out.push(' ');
        out.push_str(&domain);
    }
    if preset.protocol_mode == ProtocolMode::Strict {
        out.push_str(match (en, is_action_call) {
            (true, true) => {
                " Strict protocol: include all judge/chair requests for documents or evidence and scheduled next hearing dates; exclude actions already completed during this session and ongoing appeals in other courts."
            }
            (false, true) => {
                " Строгий протокол: включи все требования суда представить документы/доказательства и назначенную дату следующего заседания; не включай действия, уже выполненные на заседании, и уже идущее обжалование в другой инстанции."
            }
            (true, false) => {
                " Strict protocol: state the procedural stage and true outcome explicitly in the overview (if a next date was set, no ruling on the merits was made — never present recited claims as a court decision); list exact procedural roles (plaintiff vs defendant vs judge); keep a party's citations of prior rulings separate from findings of the current court; preserve verbatim amounts, dates, statutory references, and evidentiary requirements requested by the court."
            }
            (false, false) => {
                " Строгий протокол: в сути явно укажи стадию процесса и реальный итог (если назначена новая дата, решение по существу НЕ вынесено — не выдавай оглашение требований истца за решение суда); в ролях точно зафиксируй, кто истец, кто ответчик и кто судья; отделяй ссылки сторон на прежние судебные акты от выводов текущего суда; дословно сохраняй суммы, даты, статьи и перечень документов, запрошенных судом."
            }
        });
    }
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
            "[{}] ({}, Q{}) {}",
            ev.event_id,
            kind,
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
