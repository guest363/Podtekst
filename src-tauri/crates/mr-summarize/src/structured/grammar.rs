use crate::preset::{Detail, Preset, SectionRole};
use crate::prompt::grammar::{escape_gbnf, push_json_string_and_int};

fn optional_chain(item_rule: &str, count: usize, sep: &str) -> String {
    if count <= 1 {
        return item_rule.to_owned();
    }
    format!(
        "{item_rule} ({sep} {})?",
        optional_chain(item_rule, count - 1, sep)
    )
}

fn bounded_list_with(
    item_rule: &str,
    min_items: usize,
    max_items: usize,
    sep: &str,
    edge: &str,
) -> String {
    if max_items == 0 {
        return "\"[]\"".to_owned();
    }
    let min_items = min_items.min(max_items);
    let open = if edge.is_empty() {
        "\"[\" ".to_owned()
    } else {
        format!("\"[\" {edge} ")
    };
    let close = if edge.is_empty() {
        " \"]\"".to_owned()
    } else {
        format!(" {edge} \"]\"")
    };
    if min_items == 0 {
        let chain = optional_chain(item_rule, max_items, sep);
        return format!("{open}({chain})?{close}");
    }
    let mut out = open;
    out.push_str(item_rule);
    for _ in 1..min_items {
        out.push(' ');
        out.push_str(sep);
        out.push(' ');
        out.push_str(item_rule);
    }
    let opt_count = max_items - min_items;
    if opt_count > 0 {
        let tail = optional_chain(item_rule, opt_count, sep);
        out.push_str(&format!(" ({sep} {tail})?"));
    }
    out.push_str(&close);
    out
}

#[cfg(test)]
pub(super) fn bounded_list(item_rule: &str, min_items: usize, max_items: usize) -> String {
    bounded_list_with(item_rule, min_items, max_items, "\",\"", "")
}

/// Допускает один необязательный перенос строки на границах объектов без отступов:
/// без `\n` после `[` и `,` модель Qwen проваливается в пустой массив `[]` или обрывает список на минимуме.
fn bounded_block_list(item_rule: &str, min_items: usize, max_items: usize) -> String {
    bounded_list_with(item_rule, min_items, max_items, "\",\" nl", "nl")
}

fn push_common_json_primitives(out: &mut String) {
    out.push_str("opt-str ::= \"null\" | string\n");
    out.push_str("int-list ::= \"[\" int (\",\" sp int)? (\",\" sp int)? \"]\"\n");
    out.push_str("nl ::= \"\\n\"?\n");
    out.push_str("sp ::= \" \"?\n");
    push_json_string_and_int(out);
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
    let events = bounded_block_list("event", min_events.min(max_events), max_events.max(1));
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
        " \"\\\"section_id\\\":\" sp dec-sec \",\" sp"
    } else {
        ""
    };
    let task_sec_field = if task_ids.len() > 1 {
        " \"\\\"section_id\\\":\" sp task-sec \",\" sp"
    } else {
        ""
    };
    let narr_sec_field = if non_q_narr_count > 1 {
        " \"\\\"section_id\\\":\" sp narr-sec \",\" sp"
    } else {
        ""
    };

    let mut out = String::with_capacity(1024);
    out.push_str("root ::= \"{\" nl \"\\\"events\\\":\" sp ");
    out.push_str(&events);
    out.push_str(" nl \"}\"\n");
    out.push_str("event ::= ev-agreed | ev-cond | ev-task | ev-other\n");
    out.push_str(&format!(
        "ev-agreed ::= \"{{\\\"kind\\\":\" sp \"\\\"agreed\\\",\" sp{dec_sec_field} \"\\\"summary\\\":\" sp string \",\" sp \"\\\"speaker\\\":\" sp opt-str \",\" sp \"\\\"turns\\\":\" sp int-list \"}}\"\n"
    ));
    out.push_str(&format!(
        "ev-cond ::= \"{{\\\"kind\\\":\" sp \"\\\"conditional_agreement\\\",\" sp{dec_sec_field} \"\\\"summary\\\":\" sp string \",\" sp \"\\\"condition\\\":\" sp string \",\" sp \"\\\"turns\\\":\" sp int-list \"}}\"\n"
    ));
    out.push_str(&format!(
        "ev-task ::= \"{{\\\"kind\\\":\" sp \"\\\"task\\\",\" sp{task_sec_field} \"\\\"summary\\\":\" sp string \",\" sp \"\\\"assignee\\\":\" sp opt-str \",\" sp \"\\\"due\\\":\" sp opt-str \",\" sp \"\\\"turns\\\":\" sp int-list \"}}\"\n"
    ));
    out.push_str(&format!(
        "ev-other ::= \"{{\\\"kind\\\":\" sp other-kind \",\" sp{narr_sec_field} \"\\\"summary\\\":\" sp string \",\" sp \"\\\"speaker\\\":\" sp opt-str \",\" sp \"\\\"turns\\\":\" sp int-list \"}}\"\n"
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

/// Единая GBNF-грамматика Stage 3 синтеза (решения, задачи и непустые описательные разделы):
/// `min_items = 0` и пропуск пустых секций не вынуждают модель придумывать лишние пункты.
pub fn synthesis_grammar(
    preset: &Preset,
    active_narr_ids: &[&str],
    max_per_section: usize,
) -> Option<String> {
    let cap = max_per_section.clamp(1, 10);
    build_synthesis_grammar(preset, active_narr_ids, 14, 16, &|_| cap, false)
}

/// Ограниченная по `Detail` схема Stage 3 для короткого, обычного и подробного режимов.
pub fn synthesis_grammar_for(
    preset: &Preset,
    detail: Detail,
    active_narr_ids: &[&str],
) -> Option<String> {
    let (max_dec, max_task) = detail_action_caps(detail);
    build_synthesis_grammar(
        preset,
        active_narr_ids,
        max_dec,
        max_task,
        &|sec_id| detail_narr_cap(detail, sec_id),
        false,
    )
}

/// Единая JSON-схема однопроходного прогона со ссылками на номера реплик вместо кодов событий.
pub fn single_pass_grammar(preset: &Preset, detail: Detail) -> Option<String> {
    let (max_dec, max_task) = detail_action_caps(detail);
    let narr_ids: Vec<&str> = preset
        .sections
        .iter()
        .filter(|s| matches!(s.role, SectionRole::Plain | SectionRole::Status))
        .map(|s| s.id.as_ref())
        .collect();
    build_synthesis_grammar(
        preset,
        &narr_ids,
        max_dec,
        max_task,
        &|sec_id| detail_narr_cap(detail, sec_id),
        true,
    )
}

fn detail_action_caps(detail: Detail) -> (usize, usize) {
    match detail {
        Detail::Short => (3, 4),
        Detail::Normal => (10, 12),
        Detail::Long => (14, 16),
    }
}

fn detail_narr_cap(detail: Detail, sec_id: &str) -> usize {
    let is_q = matches!(sec_id, "questions" | "open_topics");
    match detail {
        Detail::Short if is_q => 2,
        Detail::Short => 3,
        Detail::Normal if is_q => 5,
        Detail::Normal => 6,
        Detail::Long => 9,
    }
}

fn build_synthesis_grammar(
    preset: &Preset,
    active_narr_ids: &[&str],
    max_dec: usize,
    max_task: usize,
    narr_cap: &dyn Fn(&str) -> usize,
    single_pass: bool,
) -> Option<String> {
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
    if dec_ids.is_empty() && task_ids.is_empty() && active_narr_ids.is_empty() {
        return None;
    }

    let ref_rule = if single_pass { "int-list" } else { "ref-list" };
    let ref_key = if single_pass { "turns" } else { "event_refs" };
    let mut root_fields = Vec::new();
    if !dec_ids.is_empty() {
        root_fields.push(format!(
            "\"\\\"decisions\\\":\" sp {}",
            bounded_block_list("dec-item", 0, max_dec)
        ));
    }
    if !task_ids.is_empty() {
        root_fields.push(format!(
            "\"\\\"tasks\\\":\" sp {}",
            bounded_block_list("task-item", 0, max_task)
        ));
    }
    if !active_narr_ids.is_empty() {
        let mut secs = String::from("\"[\" nl ");
        for idx in 0..active_narr_ids.len() {
            if idx > 0 {
                secs.push_str(" \",\" nl ");
            }
            secs.push_str(&format!("sec{idx}"));
        }
        secs.push_str(" nl \"]\"");
        root_fields.push(format!("\"\\\"sections\\\":\" sp {secs}"));
    }

    let mut out = String::with_capacity(1536);
    out.push_str("root ::= \"{\" nl ");
    out.push_str(&root_fields.join(" \",\" nl "));
    out.push_str(" nl \"}\"\n");

    if !dec_ids.is_empty() {
        if dec_ids.len() > 1 {
            out.push_str(&format!(
                "dec-sec ::= {}\n",
                enum_literals(dec_ids.into_iter())
            ));
            out.push_str(&format!(
                "dec-item ::= \"{{\\\"section_id\\\":\" sp dec-sec \",\" sp \"\\\"text\\\":\" sp string \",\" sp \"\\\"condition\\\":\" sp opt-str \",\" sp \"\\\"{ref_key}\\\":\" sp {ref_rule} \"}}\"\n"
            ));
        } else {
            out.push_str(&format!(
                "dec-item ::= \"{{\\\"text\\\":\" sp string \",\" sp \"\\\"condition\\\":\" sp opt-str \",\" sp \"\\\"{ref_key}\\\":\" sp {ref_rule} \"}}\"\n"
            ));
        }
    }
    if !task_ids.is_empty() {
        if task_ids.len() > 1 {
            out.push_str(&format!(
                "task-sec ::= {}\n",
                enum_literals(task_ids.into_iter())
            ));
            out.push_str(&format!(
                "task-item ::= \"{{\\\"section_id\\\":\" sp task-sec \",\" sp \"\\\"action\\\":\" sp string \",\" sp \"\\\"who\\\":\" sp opt-str \",\" sp \"\\\"due\\\":\" sp opt-str \",\" sp \"\\\"{ref_key}\\\":\" sp {ref_rule} \"}}\"\n"
            ));
        } else {
            out.push_str(&format!(
                "task-item ::= \"{{\\\"action\\\":\" sp string \",\" sp \"\\\"who\\\":\" sp opt-str \",\" sp \"\\\"due\\\":\" sp opt-str \",\" sp \"\\\"{ref_key}\\\":\" sp {ref_rule} \"}}\"\n"
            ));
        }
    }
    if !active_narr_ids.is_empty() {
        for (idx, sec_id) in active_narr_ids.iter().enumerate() {
            let escaped = escape_gbnf(sec_id);
            let max_items = narr_cap(sec_id).clamp(1, 10);
            let items_list = bounded_block_list("narr-item", 0, max_items);
            out.push_str(&format!(
                "sec{idx} ::= \"{{\\\"section_id\\\":\" sp \"\\\"{escaped}\\\",\" sp \"\\\"items\\\":\" sp items{idx} \"}}\"\n"
            ));
            out.push_str(&format!("items{idx} ::= {items_list}\n"));
        }
        out.push_str(&format!(
            "narr-item ::= \"{{\\\"text\\\":\" sp string \",\" sp \"\\\"{ref_key}\\\":\" sp {ref_rule} \"}}\"\n"
        ));
    }
    if !single_pass {
        let refs_list = bounded_list_with("event-ref", 1, 3, "\",\" sp", "");
        out.push_str(&format!("ref-list ::= {refs_list}\n"));
        out.push_str("event-ref ::= \"\\\"E\" [0-9] [0-9] \"\\\"\"\n");
    }
    push_common_json_primitives(&mut out);
    Some(out)
}
