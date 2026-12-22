use std::collections::HashSet;

use crate::artifact::{DeadlineSource, SummaryItem, TaskMeta};
use crate::cues;
use crate::deadline;
use crate::preset::{Preset, SectionRole};
use crate::text::{self, Transcript, Utterance};

mod assignee;
mod clean;
pub(crate) use assignee::{
    assignee_for, assignee_from_task_text, has_first_person_commitment, has_self_takeover,
    is_degenerate_task_text, is_singular_addressed_party, validate_assignee_in_window,
    vocative_assignee_in_turns,
};
pub(crate) use clean::{clean_task_text, task_object_key};

pub(crate) struct Candidate {
    pub section_id: String,
    pub item: SummaryItem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskKind {
    Explicit,
    Need,
}

const FIRST_PERSON: &[&str] = &[
    "я сделаю",
    "я подготовлю",
    "я проверю",
    "я обновлю",
    "я доделаю",
    "я позвоню",
    "я напишу",
    "я отправлю",
    "я добавлю",
    "я назначу",
    "я выдам",
    "я проведу",
    "я заполню",
    "я перенесу",
    "я соберу",
    "я оформлю",
    "я загружу",
    "я настрою",
    "я пришлю",
    "я согласую",
    "возьму на себя",
    "беру на себя",
    "на меня",
    "беру",
    "отвечаю",
    "assign to me",
    "i will",
    "i ll",
    "i am going to",
    "i m going to",
];

/// Fallback обязан остаться заземлённым: только явные source-реплики,
/// без новых фактов.
pub(crate) fn candidates(transcript: &Transcript, preset: &Preset) -> Vec<Candidate> {
    let decisions = section_id(preset, &["decisions"], Some(SectionRole::Decision));
    let tasks = section_id(
        preset,
        &["tasks", "next_steps", "todo"],
        Some(SectionRole::Task),
    );
    let questions = section_id(preset, &["questions", "open_topics"], None);
    let known = speaker_names(&transcript.utterances);
    let mut decision_items = Vec::new();
    let mut task_items: Vec<(Candidate, u8)> = Vec::new();
    let mut question_items = Vec::new();

    for (utterance_index, utterance) in transcript.utterances.iter().enumerate() {
        let source = utterance.text.trim();
        if source.is_empty() || crate::parse::contains_injection(source) {
            continue;
        }
        let normalized = text::normalize(source);
        if let Some(section) = questions.as_ref() {
            if cues::question_line(source) {
                question_items.push(Candidate {
                    section_id: section.clone(),
                    item: plain_item(source, SectionRole::Plain, utterance_index),
                });
                continue;
            }
        }
        if let Some(section) = decisions.as_ref() {
            if cues::decision_cue(source) {
                decision_items.push(Candidate {
                    section_id: section.clone(),
                    item: plain_item(source, SectionRole::Decision, utterance_index),
                });
                continue;
            }
        }
        if let Some(section) = tasks.as_ref() {
            if let Some(kind) = task_kind(source, &normalized, &known) {
                // Обязательство без объекта («Возьму... сделаю») — шум, не задача.
                if task_object_key(source).is_none() {
                    continue;
                }
                let task = task_meta(source, &utterance.speaker, kind, &known);
                let score = task_score(kind, &task);
                let text = clean_task_text(source, task.deadline.as_deref());
                task_items.push((
                    Candidate {
                        section_id: section.clone(),
                        item: SummaryItem {
                            text,
                            role: SectionRole::Task,
                            task: Some(task),
                            source_turns: vec![utterance_index],
                            confidence: None,
                            confidence_note: None,
                        },
                    },
                    score,
                ));
            }
        }
    }

    let task_items = dedupe_tasks(task_items);
    decision_items
        .into_iter()
        .chain(task_items)
        .chain(question_items)
        .collect()
}

pub(crate) fn speaker_names(utterances: &[Utterance]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for utterance in utterances {
        let name = utterance.speaker.trim();
        if name.is_empty() || is_placeholder_name(name) {
            continue;
        }
        let key = text::normalize(name);
        if !key.is_empty() && seen.insert(key) {
            out.push(name.to_owned());
        }
    }
    out
}

pub(crate) fn person_matches(a: &str, b: &str) -> bool {
    let ta = person_tokens(a);
    let tb = person_tokens(b);
    if ta.is_empty() || tb.is_empty() {
        return false;
    }
    let (shorter, longer) = if ta.len() <= tb.len() {
        (&ta, &tb)
    } else {
        (&tb, &ta)
    };
    if shorter.len() >= 2 {
        shorter
            .iter()
            .all(|x| longer.iter().any(|y| person_token_matches(x, y)))
    } else {
        longer.iter().any(|y| person_token_matches(&shorter[0], y))
    }
}

pub(super) fn person_tokens(raw: &str) -> Vec<String> {
    raw.split(|c: char| !c.is_alphanumeric() && c != '-')
        .map(text::normalize)
        .filter(|norm| norm.chars().count() > 1 || matches!(norm.as_str(), "я" | "i"))
        .collect()
}

fn diminutive_prefix_match(short: &str, long: &str) -> bool {
    let short_len = short.chars().count();
    if short_len < 3 || !long.starts_with(short) {
        return false;
    }
    let rest = &long[short.len()..];
    if rest.is_empty() || rest.chars().count() > 4 {
        return false;
    }
    // Отчество или фамилия от мужского имени («Иванов», «Иванович») не считаются уменьшительной формой.
    !matches!(
        rest,
        "ов" | "ова"
            | "овы"
            | "ову"
            | "овым"
            | "овой"
            | "ове"
            | "ович"
            | "овна"
            | "ев"
            | "ева"
            | "евы"
            | "еву"
            | "евым"
            | "евой"
            | "еве"
            | "евич"
            | "евна"
            | "ин"
            | "ина"
            | "ины"
            | "ину"
            | "иным"
            | "иной"
            | "ине"
            | "ич"
            | "ича"
            | "ичу"
            | "ична"
    )
}

pub(crate) fn person_token_matches(a: &str, b: &str) -> bool {
    if a == b || fleeting_vowel_match(a, b) || fleeting_vowel_match(b, a) {
        return true;
    }
    if diminutive_prefix_match(a, b) || diminutive_prefix_match(b, a) {
        return true;
    }
    let common = a
        .chars()
        .zip(b.chars())
        .take_while(|(ca, cb)| ca == cb)
        .count();
    if common < 3 {
        return false;
    }
    let sa: String = a.chars().skip(common).collect();
    let sb: String = b.chars().skip(common).collect();
    // Падежные окончания без «ов/ев», чтобы имя «Иван» не склеивалось с фамилией «Иванов».
    const CASE_ENDINGS: &[&str] = &[
        "", "а", "я", "ы", "и", "е", "у", "ю", "й", "ь", "ом", "ем", "ой", "ей", "ий", "ый", "ая",
        "яя", "ого", "его", "ому", "ему", "ым", "им", "ую", "юю",
    ];
    CASE_ENDINGS.contains(&sa.as_str()) && CASE_ENDINGS.contains(&sb.as_str())
}

fn fleeting_vowel_match(nom: &str, inflected: &str) -> bool {
    // Беглая гласная («Павел»/«Павлу», «Лев»/«Льву»): префиксное сравнение не ловит выпадение «е».
    const ENDINGS: &[&str] = &["а", "у", "ом", "е"];
    if let Some(stem) = nom.strip_suffix("ел") {
        if stem.chars().count() >= 2 {
            if let Some(rest) = inflected
                .strip_prefix(stem)
                .and_then(|s| s.strip_prefix('л'))
            {
                return ENDINGS.contains(&rest);
            }
        }
    }
    if let Some(stem) = nom.strip_suffix("ец") {
        if stem.chars().count() >= 2 {
            if let Some(rest) = inflected
                .strip_prefix(stem)
                .and_then(|s| s.strip_prefix('ц'))
            {
                return matches!(rest, "" | "а" | "у" | "ом" | "ем" | "е");
            }
        }
    }
    if nom == "лев" {
        if let Some(rest) = inflected.strip_prefix("льв") {
            return ENDINGS.contains(&rest);
        }
    }
    false
}

fn section_id(preset: &Preset, ids: &[&str], fallback_role: Option<SectionRole>) -> Option<String> {
    fallback_role
        .and_then(|role| preset.sections.iter().find(|s| s.role == role))
        .or_else(|| {
            ids.iter()
                .find_map(|id| preset.sections.iter().find(|s| s.id == *id))
        })
        .map(|s| s.id.clone().into_owned())
}

fn plain_item(source: &str, role: SectionRole, utterance_index: usize) -> SummaryItem {
    SummaryItem {
        text: source.to_owned(),
        role,
        task: None,
        source_turns: vec![utterance_index],
        confidence: None,
        confidence_note: None,
    }
}

/// Иначе вступления, мнения, предложения и общие «цели» без действия
/// попадают в задачи.
pub(crate) fn task_kind(source: &str, normalized: &str, known: &[String]) -> Option<TaskKind> {
    if cues::task_rejected(source) {
        return None;
    }
    if FIRST_PERSON
        .iter()
        .any(|marker| text::contains_phrase_normalized(normalized, marker))
        || named_commitment(source, known)
    {
        return Some(TaskKind::Explicit);
    }
    let need = [
        "нужно",
        "надо",
        "необходимо",
        "задача",
        "требуется",
        "need to",
        "needs to",
    ]
    .iter()
    .any(|marker| text::contains_phrase_normalized(normalized, marker));
    if need && has_infinitive(normalized) {
        return Some(TaskKind::Need);
    }
    None
}

fn has_infinitive(normalized: &str) -> bool {
    normalized.split_whitespace().any(|word| {
        ((word.ends_with("ть") || word.ends_with("ться") || word.ends_with("ти"))
            && cues::action_verb(word))
            || (word.is_ascii() && cues::ACTION_VERBS.contains(&word))
    })
}

fn named_commitment(source: &str, known: &[String]) -> bool {
    assignee::extract_assignee_name(source, known).is_some()
}

fn known_name(token: &str, known: &[String]) -> Option<String> {
    let clean = token.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
    if clean.is_empty() {
        return None;
    }
    let norm = text::normalize(clean);
    // Точное совпадение приоритетнее падежного, чтобы «Александра» не сливалась с «Александр».
    known
        .iter()
        .find(|name| text::normalize(name) == norm)
        .or_else(|| known.iter().find(|name| person_matches(clean, name)))
        .cloned()
}

/// Нужен как второй вход в ворота задачи, когда обязательство не выражено
/// («Обновить документацию» при источнике «Обновлю документацию»).
pub(crate) fn explicit_action(text: &str) -> bool {
    text::normalize(text).split_whitespace().any(|word| {
        cues::ACTION_VERBS.contains(&word) || infinitive(word) || cues::finite_action(word)
    })
}

pub(super) fn infinitive(word: &str) -> bool {
    let word = word.trim_matches(|c: char| !c.is_alphanumeric());
    // Существительные на -сть/-чь иначе выглядят как действие.
    if matches!(
        word,
        "путь"
            | "мать"
            | "дочь"
            | "ночь"
            | "речь"
            | "суть"
            | "память"
            | "печать"
            | "сеть"
            | "треть"
            | "четверть"
    ) || word.ends_with("сть")
    {
        return false;
    }
    word.ends_with("ть") || word.ends_with("ться") || word.ends_with("ти") || word.ends_with("чь")
}

fn task_meta(source: &str, speaker: &str, kind: TaskKind, known: &[String]) -> TaskMeta {
    let deadline = deadline::find_in_text(source).map(|hit| hit.phrase);
    let source_kind = if deadline.is_some() {
        DeadlineSource::Extracted
    } else {
        DeadlineSource::Model
    };
    TaskMeta {
        assignee: assignee_for(source, Some(source), Some(speaker), known, kind),
        deadline,
        deadline_source: source_kind,
    }
}

fn task_score(kind: TaskKind, task: &TaskMeta) -> u8 {
    let mut score = if kind == TaskKind::Explicit { 10 } else { 0 };
    if task.assignee.is_some() {
        score += 1;
    }
    if task.deadline.is_some() {
        score += 1;
    }
    score
}

fn dedupe_tasks(items: Vec<(Candidate, u8)>) -> Vec<Candidate> {
    // Отпечатки считаются один раз на кандидата: раньше stems/object_key
    // пересчитывались на каждую пару, и дедупликация была O(n²) с работой на пару.
    let mut deduped: Vec<(Candidate, u8, TaskFingerprint)> = Vec::new();
    for (candidate, score) in items {
        let fingerprint = TaskFingerprint::of(&candidate.item);
        if let Some(position) = deduped
            .iter()
            .position(|(_, _, existing)| existing.matches(&fingerprint))
        {
            if score > deduped[position].1 {
                deduped[position] = (candidate, score, fingerprint);
            }
        } else {
            deduped.push((candidate, score, fingerprint));
        }
    }
    deduped
        .into_iter()
        .map(|(candidate, _, _)| candidate)
        .collect()
}

struct TaskFingerprint {
    stems: HashSet<String>,
    object_key: Option<String>,
}

impl TaskFingerprint {
    fn of(item: &SummaryItem) -> Self {
        Self {
            stems: text::stem_set(&item.text),
            object_key: task_object_key(&item.text),
        }
    }

    fn matches(&self, other: &Self) -> bool {
        self.same_object(other) || self.overlap(other)
    }

    fn same_object(&self, other: &Self) -> bool {
        self.object_key.is_some() && self.object_key == other.object_key
    }

    fn overlap(&self, other: &Self) -> bool {
        if self.stems.is_empty() || other.stems.is_empty() {
            return false;
        }
        let intersection = self.stems.intersection(&other.stems).count();
        if intersection < 2 {
            return false;
        }
        let union = self.stems.union(&other.stems).count();
        let jaccard = intersection as f64 / union.max(1) as f64;
        let containment =
            intersection as f64 / self.stems.len().min(other.stems.len()).max(1) as f64;
        jaccard >= 0.3 || containment >= 0.5
    }
}

pub(crate) fn is_placeholder_name(name: &str) -> bool {
    let normalized = text::normalize(name);
    let words: Vec<&str> = normalized.split_whitespace().collect();
    if words.is_empty() {
        return false;
    }
    let has_placeholder_tok = words.iter().any(|tok| {
        tok.starts_with("спикер")
            || tok.starts_with("speaker")
            || tok.starts_with("участник")
            || tok.starts_with("собеседник")
            || matches!(
                *tok,
                "гость" | "гостя" | "гостю" | "гостем" | "guest" | "guests"
            )
            || tok.starts_with("participant")
            || tok.starts_with("неизвестн")
            || tok.starts_with("unknown")
            || tok.starts_with("аноним")
            || tok.starts_with("anon")
            || tok.starts_with("spk")
    });
    if has_placeholder_tok {
        return true;
    }
    words.len() >= 2
        && words
            .iter()
            .any(|tok| matches!(*tok, "человек" | "person" | "user"))
        && words
            .iter()
            .any(|tok| tok.chars().all(|c| c.is_ascii_digit()) || tok.chars().count() == 1)
}

#[cfg(test)]
mod tests;
