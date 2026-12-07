use crate::preset::{self, Preset};

pub(super) fn normalize_heading(raw: &str) -> String {
    let mut s = raw.trim();
    s = s.trim_end_matches([':', '*', '`']);
    s = s.trim_start_matches(['*', '`']);
    s.to_lowercase().replace('ё', "е").trim().to_owned()
}

pub(super) fn resolve_heading<'a>(preset: &'a Preset, raw: &str) -> Option<&'a str> {
    let key = normalize_heading(raw);
    for section in preset.sections.iter() {
        if key == normalize_heading(&section.title_ru)
            || key == normalize_heading(&section.title_en)
        {
            return Some(section.id.as_ref());
        }
    }
    let stripped_raw = strip_heading_decorations(&key);
    let mut suffix_matches = preset.sections.iter().filter(|s| {
        let ru_norm = normalize_heading(&s.title_ru);
        let en_norm = normalize_heading(&s.title_en);
        let ru_tail = strip_heading_decorations(&ru_norm);
        let en_tail = strip_heading_decorations(&en_norm);
        ru_tail == key
            || en_tail == key
            || (stripped_raw != key && (ru_tail == stripped_raw || en_tail == stripped_raw))
    });
    if let (Some(first), None) = (suffix_matches.next(), suffix_matches.next()) {
        return Some(first.id.as_ref());
    }
    let mut contains_matches = preset.sections.iter().filter(|s| {
        [&s.title_ru, &s.title_en].iter().any(|t| {
            let norm = normalize_heading(t);
            let tail = strip_heading_decorations(&norm);
            tail.chars().count() >= 6 && stripped_raw.contains(tail)
        })
    });
    if let (Some(first), None) = (contains_matches.next(), contains_matches.next()) {
        return Some(first.id.as_ref());
    }
    for lookup in [key.as_str(), stripped_raw] {
        let candidates: &[&str] = match lookup {
            "кратко" | "итог" => &["brief"],
            "главное" => &["main", "brief"],
            "решения" | "договоренности" | "решения и договоренности" => {
                &["decisions", "agreements"]
            }
            "задачи"
            | "что сделать"
            | "следующие шаги"
            | "следующий шаг"
            | "дальнейшие шаги"
            | "следующие действия"
            | "план действий"
            | "шаги"
            | "поручения" => &["tasks", "next_steps", "todo"],
            "открытые вопросы" | "вопросы" | "вопросы к разбору" => {
                &["questions"]
            }
            "сделано" | "готово" => &["done"],
            "в работе" | "сейчас" => &["in_progress"],
            "блокеры и риски" | "блокеры" | "риски" => &["blockers"],
            "суть" | "обсуждали" => &["substance"],
            "стороны и роли" | "стороны" => &["parties"],
            "факты и доводы" | "факты" => &["facts"],
            "нормы и ссылки" | "нормы" => &["norms"],
            "тема и тезис" | "тема" => &["topic"],
            "ключевые понятия" | "понятия" => &["concepts"],
            "структура" => &["structure"],
            "примеры" => &["examples"],
            "что запомнить" | "выводы" => &["takeaways"],
            "темы сессии" | "темы" => &["topics"],
            "слова клиента" => &["client_words"],
            "наблюдения и гипотезы" | "наблюдения" => {
                &["observations"]
            }
            "к следующей сессии" => &["next_session"],
            "открытые темы" => &["open_topics"],
            "о чем запись" => &["about"],
            "мысли и выводы" => &["thoughts"],
            "сделать" => &["todo"],
            "ситуация" | "situation" => &["situation", "star_s"],
            "проблема" | "проблемы" | "problem" => &["problem"],
            "последствия" | "implication" => &["implication"],
            "выгода" | "ожидаемая выгода" | "need-payoff" | "need payoff" => {
                &["need_payoff"]
            }
            "task" | "задача" => &["star_t", "tasks"],
            "action" | "действия" => &["star_a"],
            "result" | "результат" => &["star_r"],
            "subjective" | "жалобы" => &["soap_s"],
            "objective" | "объективно" => &["soap_o"],
            "assessment" | "оценка" => &["soap_a"],
            "plan" | "план" => &["soap_p"],
            "brief" => &["brief"],
            "decisions" => &["decisions"],
            "tasks" | "next steps" | "action items" => &["tasks", "next_steps"],
            "open questions" | "questions" => &["questions"],
            "done" => &["done"],
            "in progress" => &["in_progress"],
            "blockers and risks" | "blockers" => &["blockers"],
            _ => &[],
        };
        if let Some(id) = candidates
            .iter()
            .find_map(|id| preset::section(preset, id).map(|s| s.id.as_ref()))
        {
            return Some(id);
        }
    }
    None
}

fn strip_heading_decorations(s: &str) -> &str {
    let mut cur = s.trim();
    for sep in [" · ", " — ", " - "] {
        if let Some((_, tail)) = cur.split_once(sep) {
            let trimmed = tail.trim();
            if !trimmed.is_empty() {
                cur = trimmed;
                break;
            }
        }
    }
    for short_sep in [". ", ": "] {
        if let Some((prefix, tail)) = cur.split_once(short_sep) {
            let p_len = prefix.trim().chars().count();
            let trimmed = tail.trim();
            if (1..=3).contains(&p_len) && !trimmed.is_empty() {
                cur = trimmed;
                break;
            }
        }
    }
    if cur.ends_with(')') {
        if let Some((head, _)) = cur.rsplit_once(" (") {
            let trimmed = head.trim();
            if !trimmed.is_empty() {
                cur = trimmed;
            }
        }
    }
    cur
}
