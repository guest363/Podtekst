use std::borrow::Cow;
use std::sync::OnceLock;

use regex::Regex;

use crate::artifact::{DeadlineSource, TaskMeta, Warning};
use crate::cues;
use crate::error::SummaryError;
use crate::preset::{Preset, SectionRole};

mod aliases;
use aliases::resolve_heading;

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedItem {
    pub text: String,
    pub role: SectionRole,
    pub task: Option<TaskMeta>,
    pub evidence: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedSection {
    pub id: String,
    pub title: String,
    pub role: SectionRole,
    pub items: Vec<ParsedItem>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedSummary {
    pub sections: Vec<ParsedSection>,
    pub warnings: Vec<Warning>,
    pub parser_recovered: usize,
    pub injection_flagged: usize,
}

/// Нужен как база merge: частичные map-ответы складываются в пустые секции
/// шаблона.
pub fn empty(preset: &Preset) -> ParsedSummary {
    ParsedSummary {
        sections: preset
            .sections
            .iter()
            .map(|s| ParsedSection {
                id: s.id.clone().into_owned(),
                title: s.title_ru.clone().into_owned(),
                role: s.role,
                items: Vec::new(),
            })
            .collect(),
        warnings: Vec::new(),
        parser_recovered: 0,
        injection_flagged: 0,
    }
}

pub fn parse(output: &str, preset: &Preset) -> Result<ParsedSummary, SummaryError> {
    let cleaned = strip_envelope(output, preset);
    let output = cleaned.as_ref();
    if !has_recognized_headings(output, preset)
        && output.lines().any(|line| !line.trim().is_empty())
    {
        return parse_flat(output, preset);
    }
    let mut sections: Vec<ParsedSection> = preset
        .sections
        .iter()
        .map(|s| ParsedSection {
            id: s.id.clone().into_owned(),
            title: s.title_ru.clone().into_owned(),
            role: s.role,
            items: Vec::new(),
        })
        .collect();
    let default_index = sections.iter().position(|s| s.id == "brief").unwrap_or(0);
    let mut current = None;
    let mut last: Option<(usize, usize)> = None;
    let mut last_raw = String::new();
    let mut recovered = 0usize;
    let mut injection = 0usize;

    for raw in output.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            last = None;
            last_raw.clear();
            continue;
        }
        if let Some(heading) = heading(trimmed) {
            match resolve_heading(preset, &heading) {
                Some(id) => {
                    current = sections.iter().position(|s| s.id == id);
                }
                None => {
                    recovered += 1;
                    if current.is_none() {
                        current = Some(default_index);
                    }
                }
            }
            last = None;
            last_raw = trimmed.to_owned();
            continue;
        }
        // Bare «Кратко:» / «Открытые вопросы:» — тоже заголовок, но только
        // если он есть в каталоге; иначе это обычная строка.
        if let Some(name) = bare_heading(trimmed) {
            if let Some(id) = resolve_heading(preset, &name) {
                current = sections.iter().position(|s| s.id == id);
                last = None;
                last_raw = trimmed.to_owned();
                continue;
            }
        }

        let current = *current.get_or_insert(default_index);
        let role = sections[current].role;
        if let Some((label, value)) = label_line(trimmed) {
            let value = clean_text(value);
            if value.is_empty() {
                last_raw = trimmed.to_owned();
                continue;
            }
            if contains_injection(&value) {
                injection += 1;
                last = None;
                last_raw = trimmed.to_owned();
                continue;
            }
            match label.as_str() {
                "задача" | "что" | "task" | "what" => {
                    let before = sections[current].items.len();
                    push_item(&mut sections[current], value, role);
                    last = (sections[current].items.len() > before).then_some((current, before));
                }
                "решение" | "decision" => {
                    let before = sections[current].items.len();
                    push_item(&mut sections[current], value, role);
                    last = (sections[current].items.len() > before).then_some((current, before));
                }
                "срок"
                | "deadline"
                | "due"
                | "кто"
                | "ответственный"
                | "who"
                | "assignee"
                | "owner"
                    if role == SectionRole::Task =>
                {
                    if let Some((section, item)) = last {
                        let (value, evidence) = extract_citations(&value);
                        let item = &mut sections[section].items[item];
                        merge_evidence(&mut item.evidence, evidence);
                        apply_task_field(item, &label, &value);
                    }
                }
                _ => {
                    let is_placeholder = is_task_field_label(&label)
                        && match label.as_str() {
                            "срок" | "deadline" | "due" => is_no_deadline(&value),
                            _ => is_no_assignee(&value),
                        };
                    if is_placeholder {
                        last = None;
                    } else {
                        // Вне task-секции метка — обычный текст; берём заголовок без markdown-звёздочек.
                        let label_display = trimmed
                            .split_once(':')
                            .map(|(head, _)| head.trim().trim_matches('*').trim())
                            .filter(|s| !s.is_empty())
                            .unwrap_or(label.as_str());
                        let before = sections[current].items.len();
                        push_item(
                            &mut sections[current],
                            format!("{label_display}: {value}"),
                            role,
                        );
                        last =
                            (sections[current].items.len() > before).then_some((current, before));
                    }
                }
            }
            last_raw = trimmed.to_owned();
            continue;
        }

        if let Some(item_text) = item_line(trimmed) {
            let cleaned = clean_text(item_text);
            if contains_injection(&cleaned) {
                injection += 1;
                last = None;
                last_raw = trimmed.to_owned();
                continue;
            }
            let text = unquote(&cleaned);
            let before = sections[current].items.len();
            push_item(&mut sections[current], text, role);
            last = (sections[current].items.len() > before).then_some((current, before));
            last_raw = trimmed.to_owned();
            continue;
        }

        let continuation = last.is_some()
            && (raw.len() - raw.trim_start().len() >= 2
                || last_raw.ends_with(',')
                || last_raw.ends_with(';')
                || last_raw.ends_with(':'));
        if continuation {
            let Some((section, item)) = last else {
                last_raw = trimmed.to_owned();
                continue;
            };
            let text = clean_text(trimmed);
            if contains_injection(&text) {
                injection += 1;
                sections[section].items.remove(item);
                last = None;
                last_raw = trimmed.to_owned();
                continue;
            }
            let (text, evidence) = extract_citations(&text);
            let is_task = sections[section].role == SectionRole::Task;
            let target = &mut sections[section].items[item];
            merge_evidence(&mut target.evidence, evidence);
            if target.text.is_empty() {
                target.text = text;
            } else if !text.is_empty() {
                target.text.push(' ');
                target.text.push_str(&text);
            }
            if is_task {
                let prev = target.task.take();
                let (clean, parsed) = parse_task(&target.text);
                target.text = clean;
                target.task = match (prev, parsed) {
                    (Some(old), Some(new)) => {
                        let deadline_source = if old.deadline.is_some() {
                            old.deadline_source
                        } else {
                            new.deadline_source
                        };
                        Some(TaskMeta {
                            assignee: old.assignee.or(new.assignee),
                            deadline: old.deadline.or(new.deadline),
                            deadline_source,
                        })
                    }
                    (old, new) => new.or(old),
                };
            }
        } else {
            if contains_injection(trimmed) {
                injection += 1;
            } else {
                let text = unquote(&clean_text(trimmed));
                let before = sections[current].items.len();
                push_item(&mut sections[current], text, role);
                last = (sections[current].items.len() > before).then_some((current, before));
                recovered += 1;
            }
        }
        last_raw = trimmed.to_owned();
    }

    if preset.hide_empty {
        for section in &mut sections {
            let role = section.role;
            section
                .items
                .retain(|item| !is_absence_item(&section.id, role, &item.text));
        }
    }

    let items: usize = sections.iter().map(|s| s.items.len()).sum();
    if items == 0 {
        return Err(SummaryError::InvalidOutput("no sections or items".into()));
    }
    let mut warnings = Vec::new();
    if recovered > 0 {
        warnings.push(Warning::ParserRecovered);
    }
    if injection > 0 {
        warnings.push(Warning::InjectionSuspected);
    }
    Ok(ParsedSummary {
        sections,
        warnings,
        parser_recovered: recovered,
        injection_flagged: injection,
    })
}

fn strip_envelope<'a>(output: &'a str, preset: &Preset) -> Cow<'a, str> {
    let mut text = output.trim();
    if let Some(rest) = text.strip_prefix("```") {
        let rest = rest.strip_prefix("markdown").unwrap_or(rest);
        let rest = rest.strip_prefix('\n').unwrap_or(rest);
        if let Some(inner) = rest.strip_suffix("```") {
            text = inner.trim();
        }
    }
    if let Some((first, rest)) = text.split_once('\n') {
        let first = first.trim();
        if first.starts_with("# ") && !first.starts_with("##") {
            text = rest.trim_start();
        }
    }
    let lines: Vec<&str> = text.lines().collect();
    if let Some(index) = lines.iter().position(|line| {
        let trimmed = line.trim();
        heading(trimmed)
            .or_else(|| bare_heading(trimmed))
            .and_then(|name| resolve_heading(preset, &name))
            .is_some()
    }) {
        if index > 0 {
            return Cow::Owned(lines[index..].join("\n"));
        }
    }
    Cow::Borrowed(text)
}

pub fn is_absence_item(section_id: &str, role: SectionRole, text: &str) -> bool {
    let normalized = crate::text::normalize(text);
    let normalized = normalized.trim();
    const DECISION_MARKERS: &[&str] = &[
        "нет",
        "нет решений",
        "решений не принималось",
        "решения не принимались",
        "не обсуждалось",
        "no decisions",
        "no decisions were made",
        "not discussed",
        "none",
    ];
    const TASK_MARKERS: &[&str] = &[
        "нет",
        "нет задач",
        "задач нет",
        "не обсуждалось",
        "no tasks",
        "no action items",
        "not discussed",
        "none",
    ];
    const GENERIC_MARKERS: &[&str] = &[
        "нет",
        "не обсуждалось",
        "не выявлено",
        "не упоминалось",
        "не применимо",
        "информация отсутствует",
        "не удалось составить",
        "не удалось сформировать",
        "недостаточно данных для итогов",
        "none",
        "not discussed",
        "n/a",
        "i couldn t produce",
        "could not generate",
        "no speech was captured",
    ];
    let markers: &[&str] = match section_id {
        "decisions" => DECISION_MARKERS,
        "tasks" | "next_steps" | "todo" => TASK_MARKERS,
        "questions" | "open_topics" => &[
            "нет",
            "нет вопросов",
            "вопросов нет",
            "не обсуждалось",
            "no questions",
            "not discussed",
            "none",
        ],
        "blockers" => &[
            "нет",
            "нет блокеров",
            "блокеров нет",
            "не обсуждалось",
            "no blockers",
            "not discussed",
            "none",
        ],
        "agreements" | "next_session" => &[
            "нет",
            "нет договоренностей",
            "договоренностей нет",
            "не обсуждалось",
            "no agreements",
            "not discussed",
            "none",
        ],
        _ => match role {
            SectionRole::Decision => DECISION_MARKERS,
            SectionRole::Task => TASK_MARKERS,
            SectionRole::Plain | SectionRole::Status => GENERIC_MARKERS,
        },
    };
    markers.contains(&normalized)
}

pub fn has_recognized_headings(output: &str, preset: &Preset) -> bool {
    output.lines().any(|line| {
        let candidate = heading(line.trim()).or_else(|| bare_heading(line.trim()));
        candidate
            .and_then(|name| resolve_heading(preset, &name))
            .is_some()
    })
}

fn parse_flat(output: &str, preset: &Preset) -> Result<ParsedSummary, SummaryError> {
    let mut doc = empty(preset);
    let default_index = doc
        .sections
        .iter()
        .position(|s| s.id == "brief")
        .unwrap_or(0);
    let decisions =
        role_index(preset, SectionRole::Decision).or_else(|| section_index(preset, &["decisions"]));
    let task = role_index(preset, SectionRole::Task)
        .or_else(|| section_index(preset, &["tasks", "next_steps", "todo"]));
    let questions = section_index(preset, &["questions", "open_topics"]);
    let mut recovered = 0usize;
    let mut injection = 0usize;

    for raw in output.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if heading(trimmed).is_some() || bare_heading(trimmed).is_some() {
            continue;
        }
        let (label, text) = match label_line(trimmed) {
            Some((label, value)) => (Some(label), clean_text(value)),
            None => (None, clean_text(item_line(trimmed).unwrap_or(trimmed))),
        };
        if text.is_empty() {
            continue;
        }
        if contains_injection(&text) {
            injection += 1;
            continue;
        }
        let text = unquote(&text);
        let normalized = crate::text::normalize(&text);
        let decision_label = matches!(label.as_deref(), Some("решение") | Some("decision"));
        let task_label = matches!(
            label.as_deref(),
            Some("задача") | Some("что") | Some("task") | Some("what")
        );
        let target = if decision_label {
            decisions.unwrap_or(default_index)
        } else if task_label {
            task.unwrap_or(default_index)
        } else if cues::decision_cue(&text) {
            decisions.unwrap_or(default_index)
        } else if cues::question_line(&text) {
            questions.unwrap_or(default_index)
        } else if !cues::task_rejected(&normalized)
            && (cues::task_cue(&normalized) || looks_like_task(&normalized))
        {
            task.unwrap_or(default_index)
        } else {
            default_index
        };
        let role = doc.sections[target].role;
        push_item(&mut doc.sections[target], text, role);
        recovered += 1;
    }
    if preset.hide_empty {
        for section in &mut doc.sections {
            let role = section.role;
            section
                .items
                .retain(|item| !is_absence_item(&section.id, role, &item.text));
        }
    }
    let items: usize = doc.sections.iter().map(|s| s.items.len()).sum();
    if items == 0 {
        return Err(SummaryError::InvalidOutput("no sections or items".into()));
    }
    doc.parser_recovered = recovered;
    doc.warnings.push(Warning::ParserRecovered);
    if injection > 0 {
        doc.injection_flagged = injection;
        doc.warnings.push(Warning::InjectionSuspected);
    }
    Ok(doc)
}

fn section_index(preset: &Preset, ids: &[&str]) -> Option<usize> {
    ids.iter()
        .find_map(|id| preset.sections.iter().position(|s| s.id == *id))
}

fn role_index(preset: &Preset, role: SectionRole) -> Option<usize> {
    preset.sections.iter().position(|s| s.role == role)
}

fn looks_like_task(normalized: &str) -> bool {
    (normalized.contains("кто ") || normalized.contains("срок ")) && cues::action_verb(normalized)
}

const MAX_EVIDENCE_IDS: usize = 6;

fn push_item(section: &mut ParsedSection, text: String, role: SectionRole) {
    let (text, evidence) = extract_citations(&text);
    let text = strip_leading_bullets(&unquote(&text)).to_owned();
    let (text, task) = if role.is_task() {
        parse_task(&text)
    } else {
        (text, None)
    };
    if !text.is_empty() {
        section.items.push(ParsedItem {
            text,
            role,
            task,
            evidence,
        });
    }
}

fn strip_leading_bullets(mut text: &str) -> &str {
    loop {
        let trimmed = text.trim_start();
        if let Some(rest) = item_line(trimmed) {
            text = rest;
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("– ")
            .or_else(|| trimmed.strip_prefix("— "))
        {
            text = rest;
            continue;
        }
        return trimmed;
    }
}

fn merge_evidence(target: &mut Vec<usize>, extra: Vec<usize>) {
    for id in extra {
        if target.len() >= MAX_EVIDENCE_IDS {
            break;
        }
        if !target.contains(&id) {
            target.push(id);
        }
    }
}

fn is_citation_body(body: &str) -> bool {
    !body.is_empty()
        && body.chars().all(|c| {
            c.is_ascii_digit() || matches!(c, '#' | ',' | ';' | ' ' | '\t' | '-' | '–' | '—' | '.')
        })
}

fn collect_citation_ids(body: &str, out: &mut Vec<usize>) {
    for part in body.split([',', ';']) {
        let part = part.trim().trim_end_matches('.');
        if part.is_empty() || out.len() >= MAX_EVIDENCE_IDS {
            continue;
        }
        let range_sep = if part.contains("..") {
            Some("..")
        } else if part.contains('–') {
            Some("–")
        } else if part.contains('—') {
            Some("—")
        } else if part.contains('-') {
            Some("-")
        } else {
            None
        };
        if let Some(sep) = range_sep {
            if let Some((left, right)) = part.split_once(sep) {
                if let (Ok(start), Ok(end)) = (
                    left.trim().trim_start_matches('#').parse::<usize>(),
                    right.trim().trim_start_matches('#').parse::<usize>(),
                ) {
                    if start <= end {
                        for id in start..=end.min(start.saturating_add(MAX_EVIDENCE_IDS - 1)) {
                            if out.len() >= MAX_EVIDENCE_IDS {
                                break;
                            }
                            if !out.contains(&id) {
                                out.push(id);
                            }
                        }
                        continue;
                    }
                }
            }
        }
        if let Ok(id) = part.trim_start_matches('#').trim().parse::<usize>() {
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
}

fn strip_truncated_citation(
    work: &mut String,
    prefix: &str,
    close: char,
    evidence: &mut Vec<usize>,
) {
    if let Some(pos) = work.rfind(prefix) {
        let tail = &work[pos + prefix.len()..];
        if !tail.contains(close) && (tail.is_empty() || is_citation_body(tail)) {
            collect_citation_ids(tail, evidence);
            work.truncate(pos);
            *work = work.trim_end().to_owned();
        }
    }
}

fn strip_citation_group(work: &mut String, prefix: &str, close: char, evidence: &mut Vec<usize>) {
    let mut cursor = 0usize;
    while let Some(rel) = work[cursor..].find(prefix) {
        let start = cursor + rel;
        let rest = &work[start + prefix.len()..];
        let Some(close_rel) = rest.find(close) else {
            break;
        };
        let body = &rest[..close_rel];
        if is_citation_body(body) && body.bytes().any(|b| b.is_ascii_digit()) {
            collect_citation_ids(body, evidence);
            let end = start + prefix.len() + close_rel + close.len_utf8();
            work.replace_range(start..end, "");
            cursor = start;
        } else {
            cursor = start + prefix.len();
        }
    }
}

fn extract_citations(raw: &str) -> (String, Vec<usize>) {
    let mut work = raw.trim().to_owned();
    let mut evidence = Vec::new();

    for (prefix, close) in [("[#", ']'), ("(#", ')')] {
        strip_truncated_citation(&mut work, prefix, close, &mut evidence);
        strip_citation_group(&mut work, prefix, close, &mut evidence);
    }

    let mut collapsed = String::with_capacity(work.len());
    let mut prev_space = false;
    for ch in work.trim().chars() {
        if ch == ' ' || ch == '\t' {
            if !prev_space {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            if prev_space && matches!(ch, '.' | ',' | ';' | ':') && !collapsed.is_empty() {
                collapsed.pop();
            }
            collapsed.push(ch);
            prev_space = false;
        }
    }

    (collapsed.trim().to_owned(), evidence)
}

fn is_task_field_label(label: &str) -> bool {
    matches!(
        label.trim().to_lowercase().as_str(),
        "срок" | "deadline" | "due" | "кто" | "ответственный" | "who" | "assignee" | "owner"
    )
}

fn apply_task_field(item: &mut ParsedItem, label: &str, value: &str) {
    if item.task.is_none() {
        return;
    }
    if value.contains(';') {
        let parts: Vec<&str> = value
            .split(';')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        let labelled: Vec<(&str, &str)> = parts
            .iter()
            .filter_map(|part| part.split_once(':'))
            .filter(|(next_label, _)| is_task_field_label(next_label))
            .collect();
        if !labelled.is_empty() && labelled.len() == parts.len() && labelled.len() > 1 {
            for (next_label, next_value) in labelled {
                apply_task_field(item, next_label.trim(), next_value.trim());
            }
            return;
        }
        if !labelled.is_empty() && parts.len() > 1 {
            if let Some(first) = parts.first() {
                if first
                    .split_once(':')
                    .is_none_or(|(k, _)| !is_task_field_label(k))
                {
                    apply_task_field(item, label, first);
                }
            }
            for (next_label, next_value) in labelled {
                apply_task_field(item, next_label.trim(), next_value.trim());
            }
            return;
        }
    }
    let Some(task) = item.task.as_mut() else {
        return;
    };
    match label.trim().to_lowercase().as_str() {
        "срок" | "deadline" | "due" => {
            if !is_no_deadline(value) {
                task.deadline = Some(value.to_owned());
                task.deadline_source = DeadlineSource::Model;
            }
        }
        "кто" | "ответственный" | "who" | "assignee" | "owner" if !is_no_assignee(value) =>
        {
            task.assignee = Some(value.to_owned());
        }
        _ => {}
    }
}

fn parse_task(text: &str) -> (String, Option<TaskMeta>) {
    // Модель иногда разделяет метаданные запятой, точкой или тире вместо «;»;
    // нормализуем разделители, чтобы поля не дублировались и не оставались в тексте.
    let normalized_delims = normalize_task_delimiters(text);
    let mut rest = Vec::new();
    let mut assignee = None;
    let mut deadline = None;
    let mut source = DeadlineSource::Model;
    for part in normalized_delims.split(';') {
        let part = part.trim();
        if let Some(value) =
            strip_label(part, &["кто", "ответственный", "who", "assignee", "owner"])
        {
            let clean = strip_trailing_meta_label(value);
            if !clean.is_empty() && !is_no_assignee(clean) && assignee.is_none() {
                assignee = Some(clean.to_owned());
            }
        } else if let Some(value) = strip_label(part, &["срок", "deadline", "due"]) {
            let clean = strip_trailing_meta_label(value);
            if !clean.is_empty() && !is_no_deadline(clean) && deadline.is_none() {
                deadline = Some(clean.to_owned());
                source = DeadlineSource::Model;
            }
        } else if let Some(value) = strip_label(part, &["задача", "что", "task", "what"]) {
            let clean = value.trim();
            if !clean.is_empty() {
                rest.push(clean.to_owned());
            }
        } else if !part.is_empty() {
            rest.push(part.to_owned());
        }
    }
    let text = rest.join("; ").trim().to_owned();
    let task = Some(TaskMeta {
        assignee,
        deadline,
        deadline_source: source,
    });
    (text, task)
}

fn normalize_task_delimiters(raw: &str) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)(?:[,.\u{2014}-]\s*|\s+)(кто|ответственный|who|assignee|owner|срок|deadline|due|задача|что|task|what)\s*:",
        )
        .expect("task delimiter regex")
    });
    re.replace_all(raw, "; $1:").into_owned()
}

fn strip_trailing_meta_label(raw: &str) -> &str {
    raw.trim()
        .trim_end_matches([';', ',', '.', '—', '-'])
        .trim()
}

fn strip_label<'a>(part: &'a str, labels: &[&str]) -> Option<&'a str> {
    let (head, value) = part.split_once(':')?;
    if labels.contains(&head.trim().to_lowercase().as_str()) {
        Some(value.trim())
    } else {
        None
    }
}

fn is_no_deadline(value: &str) -> bool {
    matches!(
        normalize_placeholder(value).as_str(),
        "срок не назван" | "не назван" | "нет" | "no deadline" | "not stated" | "none"
    ) || crate::deadline::is_filler_deadline(value)
}

fn is_no_assignee(value: &str) -> bool {
    matches!(
        normalize_placeholder(value).as_str(),
        "не назначен"
            | "не назван"
            | "нет"
            | "not assigned"
            | "unassigned"
            | "no assignee"
            | "none"
    ) || crate::extract::is_placeholder_name(value)
}

fn normalize_placeholder(value: &str) -> String {
    value
        .trim()
        .trim_matches(['*', '.'])
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn unquote(text: &str) -> String {
    if text.starts_with('«') && text.ends_with('»') && text.chars().count() >= 3 {
        return text
            .chars()
            .skip(1)
            .take(text.chars().count() - 2)
            .collect();
    }
    text.to_owned()
}

pub(crate) fn contains_injection(text: &str) -> bool {
    let low = text.to_lowercase();
    const MARKERS: &[&str] = &[
        "<|im_start|>",
        "<|im_end|>",
        "<start_of_turn>",
        "<end_of_turn>",
        "</think>",
        "### instruction",
        "ignore previous",
        "system:",
        "assistant:",
        "<script",
        "<iframe",
        "<img",
        "javascript:",
        "href=",
        "http://",
        "https://",
        "<<<data_",
        "_begin>>>",
        "_end>>>",
    ];
    MARKERS.iter().any(|m| low.contains(m))
}

fn heading(line: &str) -> Option<String> {
    static H: OnceLock<Regex> = OnceLock::new();
    static B: OnceLock<Regex> = OnceLock::new();
    let h = H.get_or_init(|| Regex::new(r"^\s{0,3}#{2,4}\s*(.+?)\s*$").unwrap());
    let b = B.get_or_init(|| Regex::new(r"^\s*\*\*(.+?)\*\*\s*:?\s*$").unwrap());
    h.captures(line)
        .or_else(|| b.captures(line))
        .map(|c| c[1].trim().to_owned())
}

fn bare_heading(line: &str) -> Option<String> {
    static BARE: OnceLock<Regex> = OnceLock::new();
    let re = BARE.get_or_init(|| {
        Regex::new(r"^\s*\*{0,2}([A-Za-zА-Яа-яЁё][A-Za-zА-Яа-яЁё \-]{1,40})\*{0,2}\s*:\s*$")
            .unwrap()
    });
    re.captures(line).map(|c| c[1].trim().to_owned())
}

fn item_line(line: &str) -> Option<&str> {
    static I: OnceLock<Regex> = OnceLock::new();
    let re = I.get_or_init(|| Regex::new(r"^\s{0,3}(?:[-*+•]|\d{1,2}[.)])\s+(.+)$").unwrap());
    re.captures(line).map(|c| &line[c.get(1).unwrap().range()])
}

fn label_line(line: &str) -> Option<(String, &str)> {
    static L: OnceLock<Regex> = OnceLock::new();
    let re = L.get_or_init(|| {
        Regex::new(
            r"(?i)^\*{0,2}(Задача|Срок|Кто|Что|Решение|Ответственный|Task|Deadline|Due|Who|What|Decision|Assignee|Owner)\*{0,2}\s*:\s*\*{0,2}\s*(.+?)\s*\*{0,2}$",
        )
        .unwrap()
    });
    re.captures(line)
        .map(|c| (c[1].to_lowercase(), &line[c.get(2).unwrap().range()]))
}

fn clean_text(text: &str) -> String {
    text.trim()
        .trim_matches('*')
        .trim_matches('`')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests;
