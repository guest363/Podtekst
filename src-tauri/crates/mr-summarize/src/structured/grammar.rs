use crate::preset::{Preset, SectionRole};

fn escape_gbnf(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' | '\r' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out
}

fn optional_chain(item_rule: &str, count: usize) -> String {
    if count <= 1 {
        return item_rule.to_owned();
    }
    format!(
        "{item_rule} (\",\" {})?",
        optional_chain(item_rule, count - 1)
    )
}

/// Строит правофакторизованное правило массива без пробелов и переносов:
/// один стек разбора на токен и ноль лишних токенов форматирования на декоде.
pub(super) fn bounded_list(item_rule: &str, min_items: usize, max_items: usize) -> String {
    if max_items == 0 {
        return "\"[]\"".to_owned();
    }
    let min_items = min_items.min(max_items);
    if min_items == 0 {
        let chain = optional_chain(item_rule, max_items);
        return format!("\"[\" ({chain})? \"]\"");
    }
    let mut out = String::from("\"[\" ");
    out.push_str(item_rule);
    for _ in 1..min_items {
        out.push_str(" \",\" ");
        out.push_str(item_rule);
    }
    let opt_count = max_items - min_items;
    if opt_count > 0 {
        let tail = optional_chain(item_rule, opt_count);
        out.push_str(&format!(" (\",\" {tail})?"));
    }
    out.push_str(" \"]\"");
    out
}

fn push_common_json_primitives(out: &mut String) {
    // Плоское правило string без квантификаторов вроде char?×240 обязательно:
    // ограниченные строки в llama.cpp обрушивают скорость генерации в десятки раз.
    out.push_str("opt-str ::= \"null\" | string\n");
    out.push_str("int-list ::= \"[\" int (\",\" int)? (\",\" int)? \"]\"\n");
    out.push_str("int ::= [0-9] [0-9]? [0-9]? [0-9]? [0-9]?\n");
    out.push_str("string ::= \"\\\"\" char* \"\\\"\"\n");
    out.push_str("char ::= [^\"\\\\\\r\\n] | \"\\\\\" (\"\\\"\" | \"\\\\\" | \"/\" | \"b\" | \"f\" | \"n\" | \"r\" | \"t\")\n");
}

fn enum_literals<'a>(items: impl Iterator<Item = &'a str>) -> String {
    let mut parts = Vec::new();
    for id in items {
        parts.push(format!("\"\\\"{}\\\"\"", escape_gbnf(id)));
    }
    if parts.is_empty() {
        "\"\\\"none\\\"\"".to_owned()
    } else {
        parts.join(" | ")
    }
}

/// Компактная GBNF-грамматика Stage 1 JSON-карты с ветвлением полей по `kind`:
/// исключает неиспользуемые `topics` и цепочки `null`-полей в большинстве событий.
pub fn json_map_grammar(preset: &Preset, min_events: usize, max_events: usize) -> String {
    let events = bounded_list("event", min_events.min(max_events), max_events.max(1));
    let dec_ids: Vec<&str> = preset
        .sections
        .iter()
        .filter(|s| s.role == SectionRole::Decision)
        .map(|s| s.id.as_ref())
        .collect();
    let task_ids: Vec<&str> = preset
        .sections
        .iter()
        .filter(|s| s.role == SectionRole::Task)
        .map(|s| s.id.as_ref())
        .collect();
    let narr_ids: Vec<&str> = preset
        .sections
        .iter()
        .filter(|s| matches!(s.role, SectionRole::Plain | SectionRole::Status))
        .map(|s| s.id.as_ref())
        .collect();
    let non_q_narr_count = narr_ids
        .iter()
        .filter(|&&id| !matches!(id, "questions" | "open_topics"))
        .count();

    let dec_sec_field = if dec_ids.len() > 1 {
        " \"\\\"section_id\\\":\" dec-sec \",\""
    } else {
        ""
    };
    let task_sec_field = if task_ids.len() > 1 {
        " \"\\\"section_id\\\":\" task-sec \",\""
    } else {
        ""
    };
    let narr_sec_field = if non_q_narr_count > 1 {
        " \"\\\"section_id\\\":\" narr-sec \",\""
    } else {
        ""
    };

    let mut out = String::with_capacity(1024);
    out.push_str("root ::= \"{\\\"events\\\":\" ");
    out.push_str(&events);
    out.push_str(" \"}\"\n");
    out.push_str("event ::= ev-agreed | ev-cond | ev-task | ev-other\n");
    out.push_str(&format!(
        "ev-agreed ::= \"{{\\\"kind\\\":\\\"agreed\\\",\"{dec_sec_field} \"\\\"summary\\\":\" string \",\\\"speaker\\\":\" opt-str \",\\\"turns\\\":\" int-list \"}}\"\n"
    ));
    out.push_str(&format!(
        "ev-cond ::= \"{{\\\"kind\\\":\\\"conditional_agreement\\\",\"{dec_sec_field} \"\\\"summary\\\":\" string \",\\\"condition\\\":\" string \",\\\"turns\\\":\" int-list \"}}\"\n"
    ));
    out.push_str(&format!(
        "ev-task ::= \"{{\\\"kind\\\":\\\"task\\\",\"{task_sec_field} \"\\\"summary\\\":\" string \",\\\"assignee\\\":\" opt-str \",\\\"due\\\":\" opt-str \",\\\"turns\\\":\" int-list \"}}\"\n"
    ));
    out.push_str(&format!(
        "ev-other ::= \"{{\\\"kind\\\":\" other-kind \",\"{narr_sec_field} \"\\\"summary\\\":\" string \",\\\"speaker\\\":\" opt-str \",\\\"turns\\\":\" int-list \"}}\"\n"
    ));
    out.push_str(
        "other-kind ::= \"\\\"proposal\\\"\" | \"\\\"fact_or_status\\\"\" | \"\\\"existing_status\\\"\" | \"\\\"external_example\\\"\" | \"\\\"wish_or_complaint\\\"\" | \"\\\"question\\\"\" | \"\\\"risk_or_blocker\\\"\" | \"\\\"cancelled\\\"\"\n",
    );
    if dec_ids.len() > 1 {
        out.push_str(&format!(
            "dec-sec ::= {}\n",
            enum_literals(dec_ids.into_iter())
        ));
    }
    if task_ids.len() > 1 {
        out.push_str(&format!(
            "task-sec ::= {}\n",
            enum_literals(task_ids.into_iter())
        ));
    }
    if non_q_narr_count > 1 {
        out.push_str(&format!(
            "narr-sec ::= {}\n",
            enum_literals(narr_ids.into_iter())
        ));
    }
    push_common_json_primitives(&mut out);
    out
}

/// GBNF-грамматика Call 3A (решения и задачи). Возвращает `None`, если пресет
/// содержит только описательные разделы (`lecture`, `star`, `soap`).
pub fn synthesis_call_a_grammar(preset: &Preset) -> Option<String> {
    let dec_ids: Vec<&str> = preset
        .sections
        .iter()
        .filter(|s| s.role == SectionRole::Decision)
        .map(|s| s.id.as_ref())
        .collect();
    let task_ids: Vec<&str> = preset
        .sections
        .iter()
        .filter(|s| s.role == SectionRole::Task)
        .map(|s| s.id.as_ref())
        .collect();
    if dec_ids.is_empty() && task_ids.is_empty() {
        return None;
    }

    let dec_list = if dec_ids.is_empty() {
        "\"[]\"".to_owned()
    } else {
        bounded_list("dec-item", 0, 12)
    };
    let task_list = if task_ids.is_empty() {
        "\"[]\"".to_owned()
    } else {
        bounded_list("task-item", 0, 14)
    };
    let refs_list = bounded_list("event-ref", 1, 3);

    let mut out = String::with_capacity(1024);
    out.push_str("root ::= \"{\\\"decisions\\\":\" ");
    out.push_str(&dec_list);
    out.push_str(" \",\\\"tasks\\\":\" ");
    out.push_str(&task_list);
    out.push_str(" \"}\"\n");
    if !dec_ids.is_empty() {
        if dec_ids.len() > 1 {
            out.push_str(&format!(
                "dec-sec ::= {}\n",
                enum_literals(dec_ids.into_iter())
            ));
            out.push_str(
                "dec-item ::= \"{\\\"section_id\\\":\" dec-sec \",\\\"text\\\":\" string \",\\\"condition\\\":\" opt-str \",\\\"event_refs\\\":\" ref-list \"}\"\n",
            );
        } else {
            out.push_str(
                "dec-item ::= \"{\\\"text\\\":\" string \",\\\"condition\\\":\" opt-str \",\\\"event_refs\\\":\" ref-list \"}\"\n",
            );
        }
    }
    if !task_ids.is_empty() {
        if task_ids.len() > 1 {
            out.push_str(&format!(
                "task-sec ::= {}\n",
                enum_literals(task_ids.into_iter())
            ));
            out.push_str(
                "task-item ::= \"{\\\"section_id\\\":\" task-sec \",\\\"action\\\":\" string \",\\\"who\\\":\" opt-str \",\\\"due\\\":\" opt-str \",\\\"event_refs\\\":\" ref-list \"}\"\n",
            );
        } else {
            out.push_str(
                "task-item ::= \"{\\\"action\\\":\" string \",\\\"who\\\":\" opt-str \",\\\"due\\\":\" opt-str \",\\\"event_refs\\\":\" ref-list \"}\"\n",
            );
        }
    }
    out.push_str(&format!("ref-list ::= {refs_list}\n"));
    out.push_str("event-ref ::= \"\\\"E\" [0-9] [0-9] \"\\\"\"\n");
    push_common_json_primitives(&mut out);
    Some(out)
}

/// GBNF-грамматика Call 3B (описательные разделы и статусы в порядке каталога).
pub fn synthesis_call_b_grammar(preset: &Preset, max_per_section: usize) -> Option<String> {
    let narrative_ids: Vec<&str> = preset
        .sections
        .iter()
        .filter(|s| matches!(s.role, SectionRole::Plain | SectionRole::Status))
        .map(|s| s.id.as_ref())
        .collect();
    if narrative_ids.is_empty() {
        return None;
    }

    let min_items = usize::from(!preset.hide_empty);
    let max_items = max_per_section.clamp(min_items.max(1), 10);
    let items_list = bounded_list("narr-item", min_items, max_items);
    let refs_list = bounded_list("event-ref", 1, 3);

    let mut out = String::with_capacity(1024);
    out.push_str("root ::= \"{\\\"sections\\\":[\" ");
    for (idx, _) in narrative_ids.iter().enumerate() {
        if idx > 0 {
            out.push_str(" \",\" ");
        }
        out.push_str(&format!("sec{idx}"));
    }
    out.push_str(" \"]}\"\n");
    for (idx, sec_id) in narrative_ids.iter().enumerate() {
        let escaped = escape_gbnf(sec_id);
        out.push_str(&format!(
            "sec{idx} ::= \"{{\\\"section_id\\\":\\\"{escaped}\\\",\\\"items\\\":\" item-list \"}}\"\n"
        ));
    }
    out.push_str(&format!("item-list ::= {items_list}\n"));
    out.push_str(
        "narr-item ::= \"{\\\"text\\\":\" string \",\\\"event_refs\\\":\" ref-list \"}\"\n",
    );
    out.push_str(&format!("ref-list ::= {refs_list}\n"));
    out.push_str("event-ref ::= \"\\\"E\" [0-9] [0-9] \"\\\"\"\n");
    push_common_json_primitives(&mut out);
    Some(out)
}
