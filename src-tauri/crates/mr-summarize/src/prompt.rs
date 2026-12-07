use sha2::{Digest, Sha256};

use crate::preset::Preset;
use crate::text::{Language, Utterance};

pub(crate) mod grammar;
pub use grammar::{build_verify_with_nonce, verify_batch_grammar, verify_grammar};

/// Версия промпта входит в артефакт: по ней видно, каким промптом получены
/// итоги.
pub const PROMPT_VARIANT: &str = "hybrid-v10";

fn replace_ascii_ci(text: &str, needle: &str, with: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let needle_lower = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find(&needle_lower) {
        let idx = pos + rel;
        out.push_str(&text[pos..idx]);
        out.push_str(with);
        pos = idx + needle.len();
    }
    out.push_str(&text[pos..]);
    out
}

pub fn sanitize_field(raw: &str) -> String {
    let clean = replace_ascii_ci(&sanitize_data(raw), "</think>", "< /think>");
    replace_ascii_ci(&clean, "<<<DATA_", "< < <DATA_")
        .replace('#', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn append_speaker_and_chatter_rules(system: &mut String, preset: &Preset, en: bool) {
    if !preset.ignore_chatter {
        system.push_str(if en {
            " Organizational arrangements about call logistics or scheduling may be noted if relevant."
        } else {
            " Допускается фиксировать организационные договорённости о связи и времени подключения, если они значимы."
        });
    }
    if !preset.speaker_primary.is_empty() {
        if en {
            system.push_str(" On conflicts, prioritize ");
            system.push_str(&preset.speaker_primary.join(", "));
            if preset.speaker_secondary.is_empty() {
                system.push_str(" over other speakers.");
            } else {
                system.push_str(" over ");
                system.push_str(&preset.speaker_secondary.join(", "));
                system.push('.');
            }
        } else {
            system.push_str(" Приоритет при противоречиях: слова ");
            system.push_str(&preset.speaker_primary.join(", "));
            if preset.speaker_secondary.is_empty() {
                system.push_str(" важнее остальных.");
            } else {
                system.push_str(" важнее слов ");
                system.push_str(&preset.speaker_secondary.join(", "));
                system.push('.');
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Prompt {
    pub system: String,
    pub user: String,
    pub nonce: String,
    pub prompt_version: String,
}

pub(crate) fn data_block(nonce: &str, body: &str) -> String {
    format!("\n<<<DATA_{nonce}_BEGIN>>>\n{body}\n<<<DATA_{nonce}_END>>>\n")
}

pub(crate) fn is_diarization_collapsed(utterances: &[Utterance], preset: &Preset) -> bool {
    if preset.id == "lecture" {
        return false;
    }
    let non_empty: Vec<&Utterance> = utterances
        .iter()
        .filter(|u| !u.text.trim().is_empty())
        .collect();
    if non_empty.len() < 6 {
        return false;
    }
    let mut distinct = std::collections::HashSet::new();
    for u in non_empty {
        let spk = crate::text::normalize(&u.speaker);
        if !spk.is_empty() {
            distinct.insert(spk);
        }
    }
    distinct.len() <= 1
}

pub(crate) fn sanitize_data(text: &str) -> String {
    let clean = replace_ascii_ci(text, "<think>", "< think >");
    let clean = replace_ascii_ci(&clean, "</think>", "< /think >");
    clean
        .replace("<|im_start|>", "< |im_start| >")
        .replace("<|im_end|>", "< |im_end| >")
        .replace("<start_of_turn>", "< start_of_turn >")
        .replace("<end_of_turn>", "< end_of_turn >")
}

pub(crate) fn format_turn_line(index: usize, speaker: &str, text: &str) -> String {
    format!("[#{index} | {speaker}]: {text}")
}

const COALESCE_GAP_SEC: f64 = 3.0;
const COALESCE_MAX_CHARS: usize = 260;
const COALESCE_MAX_TURNS: usize = 3;

pub(crate) fn format_transcript_turns<'a>(
    utterances: impl Iterator<Item = (usize, &'a Utterance)>,
    total_non_empty: usize,
    initial_speaker: &str,
    ignore_chatter: bool,
) -> String {
    let coalesce = total_non_empty > 5;
    let mut lines: Vec<String> = Vec::new();
    let mut prev_speaker = String::new();
    let mut last_seen_speaker = sanitize_data(
        &initial_speaker
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    );
    let mut prev_end = 0.0f64;
    let mut prev_closed_sentence = false;
    let mut cur_chars = 0usize;
    let mut cur_turns = 0usize;

    for (index, utterance) in utterances {
        if utterance.text.trim().is_empty() {
            continue;
        }
        let speaker = sanitize_data(
            &utterance
                .speaker
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        );
        let same_speaker = !last_seen_speaker.is_empty() && speaker == last_seen_speaker;
        last_seen_speaker = speaker.clone();
        if ignore_chatter
            && crate::noise::skip_utterance_in_prompt_turn(
                &utterance.text,
                total_non_empty,
                same_speaker,
            )
        {
            continue;
        }
        let text = sanitize_data(
            &utterance
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        );
        let text_chars = text.chars().count();
        let can_merge = coalesce
            && !lines.is_empty()
            && !speaker.is_empty()
            && speaker == prev_speaker
            && cur_turns < COALESCE_MAX_TURNS
            && utterance.start >= prev_end
            && utterance.start - prev_end <= COALESCE_GAP_SEC
            && (!prev_closed_sentence || cur_chars < 60)
            && cur_chars + text_chars <= COALESCE_MAX_CHARS;
        if can_merge {
            // Склейка коротких разорванных фрагментов одного спикера сохраняет его авторство для 4B.
            if let Some(last) = lines.last_mut() {
                last.push_str(&format!(" [#{index}] {text}"));
            }
            cur_chars += text_chars + 1;
            cur_turns += 1;
        } else {
            lines.push(format_turn_line(index, &speaker, &text));
            prev_speaker = speaker;
            cur_chars = text_chars;
            cur_turns = 1;
        }
        prev_end = utterance.end;
        prev_closed_sentence = text.ends_with(['.', '!', '?']);
    }
    lines.join("\n")
}

const MAX_SPEAKER_NAME_CHARS: usize = 60;
const MAX_ROSTER_CHARS: usize = 400;

pub(crate) fn append_speakers(user: &mut String, utterances: &[Utterance], language: Language) {
    let mut speakers: Vec<String> = Vec::new();
    let mut total_chars = 0usize;
    for raw in crate::extract::speaker_names(utterances) {
        let name = sanitize_field(&raw);
        let len = name.chars().count();
        // Аномально длинные метки спикеров не являются именами и раздувают промпт.
        if len == 0 || len > MAX_SPEAKER_NAME_CHARS {
            continue;
        }
        if speakers.len() >= 20 || total_chars + len > MAX_ROSTER_CHARS {
            break;
        }
        total_chars += len + 2;
        speakers.push(name);
    }
    let has_placeholder = utterances
        .iter()
        .any(|u| !u.speaker.trim().is_empty() && crate::extract::is_placeholder_name(&u.speaker));
    if speakers.is_empty() && !has_placeholder {
        return;
    }
    if !speakers.is_empty() {
        if language == Language::En {
            user.push_str(&format!(
                "Participants: {}. Keep names exact; do not mix first and last names.\n",
                speakers.join(", ")
            ));
        } else {
            user.push_str(&format!(
                "Участники: {}. Сохраняй имена и фамилии точно, не смешивай их между разными людьми.\n",
                speakers.join(", ")
            ));
        }
    }
    if has_placeholder {
        if language == Language::En {
            user.push_str(
                "Note: anonymous labels like \"Speaker 1\" may refer to different people; distinguish them by context and do not invent surnames.\n",
            );
        } else {
            user.push_str(
                "Внимание: анонимная метка вроде «Собеседник 1» может относиться к разным участникам — различай их по обращениям в репликах, не смешивай разных людей и не приписывай неподтверждённые фамилии.\n",
            );
        }
    }
}

pub(crate) fn append_collapse_guard(
    user: &mut String,
    preset: &Preset,
    utterances: &[Utterance],
    language: Language,
) {
    let has_ya = crate::extract::speaker_names(utterances)
        .into_iter()
        .any(|s| matches!(crate::text::normalize(&s).as_str(), "я" | "me"));
    if is_diarization_collapsed(utterances, preset) {
        user.push_str(if language == Language::En {
            "One-mic notice: all turns share one label — never assign tasks from speaker label or \"Me\" unless a person is explicitly named in the spoken text.\n"
        } else {
            "Внимание (один канал): все реплики помечены одним спикером — не выводи исполнителя из метки спикера или «Я», ставь исполнителя только если имя прямо названо в тексте.\n"
        });
    } else if !has_ya && !utterances.is_empty() {
        user.push_str(if language == Language::En {
            "Do not use \"Me\" or \"I\" as an assignee.\n"
        } else {
            "Не указывай «Я» в качестве исполнителя.\n"
        });
    }
}

// Nonce выводится только из содержания: промпт одной встречи повторяется побайтово, и итог
// воспроизводим от запуска к запуску. Подобрать расшифровку с собственным nonce - это поиск
// фиксированной точки хеша, не проще случайного значения.
pub fn new_nonce(utterances: &[Utterance]) -> String {
    let mut hash = Sha256::new();
    for u in utterances {
        hash.update(u.speaker.as_bytes());
        hash.update(u.text.as_bytes());
    }
    let digest = hash.finalize();
    let mut out = String::with_capacity(32);
    for byte in digest.iter().take(16) {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub fn nonce_in_output(output: &str, nonce: &str) -> bool {
    output.contains(nonce)
}

#[cfg(test)]
mod tests;
