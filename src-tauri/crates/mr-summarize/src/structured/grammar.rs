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
        "{item_rule} (\",\" ws {})?",
        optional_chain(item_rule, count - 1)
    )
}

/// Строит правофакторизованное правило массива со вложенными опционалами вместо
/// перебора плоских веток: грамматика держит один стек разбора на токен и не тратит лишний разбор.
pub(super) fn bounded_list(item_rule: &str, min_items: usize, max_items: usize) -> String {
    if max_items == 0 {
        return "\"[\" ws \"]\"".to_owned();
    }
    let min_items = min_items.min(max_items);
    if min_items == 0 {
        let chain = optional_chain(item_rule, max_items);
        return format!("\"[\" ws ({chain})? ws \"]\"");
    }
    let mut out = String::from("\"[\" ws ");
    out.push_str(item_rule);
    for _ in 1..min_items {
        out.push_str(" \",\" ws ");
        out.push_str(item_rule);
    }
    let opt_count = max_items - min_items;
    if opt_count > 0 {
        let tail = optional_chain(item_rule, opt_count);
        out.push_str(&format!(" (\",\" ws {tail})?"));
    }
    out.push_str(" ws \"]\"");
    out
}

fn push_common_json_primitives(out: &mut String) {
    // Плоское правило string без квантификаторов вроде char?×240 обязательно:
    // ограниченные строки в llama.cpp обрушивают скорость генерации в десятки раз.
    out.push_str("opt-str ::= \"null\" | string\n");
    out.push_str("int-list ::= \"[\" ws int (\",\" ws int)? (\",\" ws int)? ws \"]\"\n");
    out.push_str("int ::= [0-9] [0-9]? [0-9]? [0-9]? [0-9]?\n");
    out.push_str("string ::= \"\\\"\" char* \"\\\"\"\n");
    out.push_str("char ::= [^\"\\\\\\r\\n] | \"\\\\\" (\"\\\"\" | \"\\\\\" | \"/\" | \"b\" | \"f\" | \"n\" | \"r\" | \"t\")\n");
    out.push_str("ws ::= [ \\t\\n]*\n");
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

/// GBNF-грамматика Stage 1 JSON-карты: фиксирует типы событий, разделы пресета
/// и 1–3 номера реплик на событие без посимвольных ограничений на строки.
pub fn json_map_grammar(preset: &Preset, min_events: usize, max_events: usize) -> String {
    let min_topics = usize::from(min_events > 0);
    let topics = bounded_list("string", min_topics, 3);
    let events = bounded_list("event", min_events.min(max_events), max_events.max(1));
    let sec_ids = enum_literals(
        preset
            .sections
            .iter()
            .map(|s| s.id.as_ref())
            .chain(std::iter::once("none")),
    );

    let mut out = String::with_capacity(1024);
    out.push_str("root ::= \"{\" ws \"\\\"topics\\\":\" ws ");
    out.push_str(&topics);
    out.push_str(" \",\" ws \"\\\"events\\\":\" ws ");
    out.push_str(&events);
    out.push_str(" ws \"}\"\n");
    out.push_str(
        "event ::= \"{\" ws \"\\\"kind\\\":\" ws kind \",\" ws \"\\\"section_id\\\":\" ws sec-id \",\" ws \"\\\"summary\\\":\" ws string \",\" ws \"\\\"speaker\\\":\" ws opt-str \",\" ws \"\\\"assignee\\\":\" ws opt-str \",\" ws \"\\\"due\\\":\" ws opt-str \",\" ws \"\\\"condition\\\":\" ws opt-str \",\" ws \"\\\"turns\\\":\" ws int-list ws \"}\"\n",
    );
    out.push_str(
        "kind ::= \"\\\"agreed\\\"\" | \"\\\"conditional_agreement\\\"\" | \"\\\"proposal\\\"\" | \"\\\"task\\\"\" | \"\\\"fact_or_status\\\"\" | \"\\\"existing_status\\\"\" | \"\\\"external_example\\\"\" | \"\\\"wish_or_complaint\\\"\" | \"\\\"question\\\"\" | \"\\\"risk_or_blocker\\\"\" | \"\\\"cancelled\\\"\"\n",
    );
    out.push_str(&format!("sec-id ::= {sec_ids}\n"));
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
        "\"[\" ws \"]\"".to_owned()
    } else {
        bounded_list("dec-item", 0, 14)
    };
    let task_list = if task_ids.is_empty() {
        "\"[\" ws \"]\"".to_owned()
    } else {
        bounded_list("task-item", 0, 16)
    };
    let refs_list = bounded_list("event-ref", 1, 4);

    let mut out = String::with_capacity(1024);
    out.push_str("root ::= \"{\" ws \"\\\"decisions\\\":\" ws ");
    out.push_str(&dec_list);
    out.push_str(" \",\" ws \"\\\"tasks\\\":\" ws ");
    out.push_str(&task_list);
    out.push_str(" ws \"}\"\n");
    if !dec_ids.is_empty() {
        out.push_str(&format!(
            "dec-sec ::= {}\n",
            enum_literals(dec_ids.into_iter())
        ));
        out.push_str(
            "dec-item ::= \"{\" ws \"\\\"section_id\\\":\" ws dec-sec \",\" ws \"\\\"text\\\":\" ws string \",\" ws \"\\\"condition\\\":\" ws opt-str \",\" ws \"\\\"event_refs\\\":\" ws ref-list ws \"}\"\n",
        );
    }
    if !task_ids.is_empty() {
        out.push_str(&format!(
            "task-sec ::= {}\n",
            enum_literals(task_ids.into_iter())
        ));
        out.push_str(
            "task-item ::= \"{\" ws \"\\\"section_id\\\":\" ws task-sec \",\" ws \"\\\"action\\\":\" ws string \",\" ws \"\\\"who\\\":\" ws opt-str \",\" ws \"\\\"due\\\":\" ws opt-str \",\" ws \"\\\"event_refs\\\":\" ws ref-list ws \"}\"\n",
        );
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
    let refs_list = bounded_list("event-ref", 0, 3);

    let mut out = String::with_capacity(1024);
    out.push_str("root ::= \"{\" ws \"\\\"sections\\\":\" ws \"[\" ws ");
    for (idx, _) in narrative_ids.iter().enumerate() {
        if idx > 0 {
            out.push_str(" \",\" ws ");
        }
        out.push_str(&format!("sec{idx}"));
    }
    out.push_str(" ws \"]\" ws \"}\"\n");
    for (idx, sec_id) in narrative_ids.iter().enumerate() {
        let escaped = escape_gbnf(sec_id);
        out.push_str(&format!(
            "sec{idx} ::= \"{{\\\"section_id\\\":\\\"{escaped}\\\",\\\"items\\\":\" ws item-list ws \"}}\"\n"
        ));
    }
    out.push_str(&format!("item-list ::= {items_list}\n"));
    out.push_str(
        "narr-item ::= \"{\" ws \"\\\"text\\\":\" ws string \",\" ws \"\\\"event_refs\\\":\" ws ref-list ws \"}\"\n",
    );
    out.push_str(&format!("ref-list ::= {refs_list}\n"));
    out.push_str("event-ref ::= \"\\\"E\" [0-9] [0-9] \"\\\"\"\n");
    push_common_json_primitives(&mut out);
    Some(out)
}
