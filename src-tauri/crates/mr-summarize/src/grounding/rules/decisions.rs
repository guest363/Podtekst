use std::collections::{BTreeSet, HashSet};

use crate::cues;
use crate::cues::decision_rejected;
use crate::text::{self, Utterance};

use super::datetime::numbers_supported_with_speakers;

pub(crate) fn reversal_signal(text: &str) -> bool {
    let normalized = text::normalize(text);
    normalized.split_whitespace().any(|word| {
        [
            "отмен",
            "отказал",
            "передумал",
            "cancel",
            "revoke",
            "withdraw",
        ]
        .iter()
        .any(|prefix| word.starts_with(prefix))
    }) || ["не будем", "не делаем", "не решили", "no longer"]
        .iter()
        .any(|phrase| text::contains_phrase_normalized(&normalized, phrase))
}

pub(crate) fn status_quo_revert(source: &str) -> bool {
    let norm = text::normalize(source);
    [
        "как раньше",
        "по старому",
        "как обычно",
        "по прежнему",
        "ничего не убираем",
        "keep as before",
        "as usual",
    ]
    .iter()
    .any(|p| text::contains_phrase_normalized(&norm, p))
}

pub(crate) fn explicit_decision(clause: &str) -> bool {
    let normalized = text::normalize(clause);
    cues::DECISION_CUES
        .iter()
        .filter(|&&cue| !matches!(cue, "решение" | "decision"))
        .chain(
            [
                "подтверждаю",
                "согласовано",
                "утверждено",
                "так и сделаем",
                "договорились",
                "решено",
                "принято",
                "давай сделаем",
                "давайте сделаем",
                "делаем так",
                "go ahead",
            ]
            .iter(),
        )
        .any(|cue| text::contains_phrase_normalized(&normalized, cue))
        && !decision_rejected(clause)
        && !reversal_signal(clause)
        && !cues::decision_recap(clause)
        && !cues::question_line(clause)
        && ![
            "предлага",
            "предлож",
            "может быть",
            "suggest",
            "propos",
            "could",
        ]
        .iter()
        .any(|marker| normalized.contains(marker))
}

// shortcut: direct proof requires the same wording, use the local review for paraphrases or assent.
pub(crate) fn verbatim_decision(item: &str, source: &str) -> bool {
    let topic = text::normalize(item);
    source.split_inclusive(['.', '!', '?', ';']).any(|clause| {
        explicit_decision(clause)
            && text::contains_phrase_normalized(&text::normalize(clause), &topic)
    })
}

pub(crate) fn decision_topic(item: &str) -> HashSet<String> {
    let mut topic = text::stem_set(item);
    for cue in cues::DECISION_CUES
        .iter()
        .chain(["подтвердили", "подтверждено", "согласовано"].iter())
    {
        topic.remove(&text::stem_token(cue));
    }
    topic
}

pub(crate) fn confirmed_decision(
    context: &BTreeSet<usize>,
    cited: &[usize],
    topic: &HashSet<String>,
    utterances: &[Utterance],
) -> bool {
    let relates = |text| !topic.is_disjoint(&text::stem_set(text));
    cited.iter().copied().any(|i| {
        let reply = &utterances[i].text;
        let topical_approval = reply
            .split_inclusive(['.', '!', '?', ';'])
            .any(|clause| explicit_decision(clause) && relates(clause));
        let short_approval = matches!(
            text::normalize(reply).as_str(),
            "да" | "да согласовано"
                | "да согласен"
                | "да согласна"
                | "согласовано"
                | "договорились"
                | "принято"
                | "так и сделаем"
                | "yes"
                | "agreed"
                | "approved"
                | "go ahead"
        ) && i.checked_sub(1).is_some_and(|previous| {
            cited.contains(&previous)
                && relates(&utterances[previous].text)
                && !decision_rejected(&utterances[previous].text)
        });
        (topical_approval || short_approval)
            && !super::super::evidence::cancelled_after(i, context, topic, "", utterances)
    })
}

pub(crate) fn has_explicit_condition_cue(clean: &str) -> bool {
    let norm = text::normalize(clean);
    if norm.is_empty() || norm.starts_with("если что") {
        return false;
    }
    let words: Vec<&str> = norm.split_whitespace().collect();
    if [
        "при условии",
        "пока не",
        "до тех пор",
        "в обмен",
        "при наличии",
        "при подтверждении",
        "если",
        "кроме",
        "только",
        "после",
        "без",
        "if",
        "unless",
        "except",
        "until",
        "provided",
        "closed",
        "limit",
    ]
    .iter()
    .any(|cue| text::contains_phrase_normalized(&norm, cue))
    {
        return true;
    }
    let has_pri_clause = words.windows(2).any(|w| {
        w[0] == "при" && !matches!(w[1], "чем" | "том" | "этом") && w[1].chars().count() >= 3
    });
    has_pri_clause
        || words
            .iter()
            .any(|w| w.starts_with("закрыт") || w.starts_with("лимит") || w.starts_with("огранич"))
}

pub(crate) fn condition_supported(cond: &str, source_text: &str, speakers: &[&str]) -> bool {
    let clean = cond.trim();
    if clean.is_empty()
        || clean.contains('?')
        || clean.chars().count() > 100
        || clean.split_whitespace().count() > 15
        || !has_explicit_condition_cue(clean)
        || !numbers_supported_with_speakers(clean, source_text, speakers)
    {
        return false;
    }
    let cond_stems = text::stem_set(clean);
    if cond_stems.is_empty() {
        return false;
    }
    let src_stems = text::stem_set(source_text);
    let hits = cond_stems.intersection(&src_stems).count();
    if cond_stems.len() <= 2 {
        hits == cond_stems.len()
    } else {
        hits * 3 >= cond_stems.len() * 2
    }
}

pub(crate) fn strip_ungrounded_condition(
    text: &str,
    window_text: &str,
    window_speakers: &[&str],
) -> String {
    let trimmed = text.trim();
    for tag in [" (условие: ", " (condition: "] {
        if let Some(pos) = trimmed.rfind(tag) {
            if let Some(cond) = trimmed[pos + tag.len()..].strip_suffix(')') {
                if !condition_supported(cond, window_text, window_speakers) {
                    return trimmed[..pos].trim_end().to_owned();
                }
            }
        }
    }
    text.to_owned()
}
