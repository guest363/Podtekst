use serde::Deserialize;

use crate::artifact::{ItemConfidence, SummaryItem, TaskMeta};
use crate::deadline;
use crate::extract;
use crate::parse::ParsedItem;
use crate::preset::{Preset, SectionRole};
use crate::text::{self, Language, Transcript, Utterance};

use super::evidence::{cancelled_after, CheckCtx};
use super::rerank::{ItemEval, MAX_SOURCE_TURNS};
use super::rules::{decision_topic, numbers_supported_with_speakers, strip_ungrounded_condition};

// При дедуплицированном блоке EXCERPTS 4 действия укладываются в одно компактное окно.
pub const MAX_VERIFY_BATCH: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum VerifyKind {
    Decision,
    Task,
    Question,
    AttributedClaim,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyCandidate {
    pub id: usize,
    pub kind: VerifyKind,
    pub text: String,
    pub model_assignee: Option<String>,
    pub model_deadline: Option<String>,
    pub window_turns: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyVerdict {
    pub id: usize,
    /// Дословный фрагмент из реплик окна, найденный моделью до вердикта.
    pub quote: Option<String>,
    pub confirmed: bool,
    pub uncertain: bool,
    pub note: Option<String>,
    pub assignee: Option<String>,
    pub deadline: Option<String>,
    pub turns: Vec<usize>,
}

/// Локальная точечная сверка решений, задач, вопросов и спорной атрибуции по окну реплик.
pub trait ClaimVerifier {
    fn is_active(&self) -> bool {
        true
    }

    fn verify_claims(
        &mut self,
        candidates: &[VerifyCandidate],
        transcript: &Transcript,
        preset: &Preset,
        language: Language,
    ) -> Result<Vec<VerifyVerdict>, String>;

    fn verify_claims_batches(
        &mut self,
        batches: &[&[VerifyCandidate]],
        transcript: &Transcript,
        preset: &Preset,
        language: Language,
    ) -> Vec<Result<Vec<VerifyVerdict>, String>> {
        batches
            .iter()
            .map(|batch| self.verify_claims(batch, transcript, preset, language))
            .collect()
    }
}

/// Заглушка без LLM-проверки: оставляет только детерминированный fast-path.
pub struct NoVerifier;

impl ClaimVerifier for NoVerifier {
    fn is_active(&self) -> bool {
        false
    }

    fn verify_claims(
        &mut self,
        _candidates: &[VerifyCandidate],
        _transcript: &Transcript,
        _preset: &Preset,
        _language: Language,
    ) -> Result<Vec<VerifyVerdict>, String> {
        Ok(Vec::new())
    }
}

#[derive(Deserialize)]
struct RawVerdict {
    #[serde(default)]
    id: usize,
    #[serde(default)]
    quote: Option<String>,
    status: String,
    #[serde(default)]
    assignee: Option<String>,
    #[serde(default)]
    deadline: Option<String>,
    #[serde(default)]
    turns: Vec<usize>,
    #[serde(default)]
    note: Option<String>,
}

fn clean_note(raw: Option<&str>) -> Option<String> {
    let raw = raw?.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = raw.trim();
    if trimmed.is_empty() || matches!(trimmed.to_ascii_lowercase().as_str(), "null" | "none" | "-")
    {
        return None;
    }
    let mut out: String = trimmed.chars().take(160).collect();
    out = out.trim().to_owned();
    (!out.is_empty()).then_some(out)
}

fn to_verdict(row: RawVerdict) -> VerifyVerdict {
    let uncertain = row.status.eq_ignore_ascii_case("uncertain");
    VerifyVerdict {
        id: row.id,
        quote: clean_note(row.quote.as_deref()),
        confirmed: row.status.eq_ignore_ascii_case("confirmed"),
        uncertain,
        note: clean_note(row.note.as_deref()),
        assignee: row.assignee.filter(|s| !s.trim().is_empty()),
        deadline: row.deadline.filter(|s| !s.trim().is_empty()),
        turns: row.turns,
    }
}

pub fn parse_verdicts_json(raw: &str) -> Result<Vec<VerifyVerdict>, String> {
    let trimmed = raw.trim();
    if let (Some(obj_start), Some(obj_end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if obj_start <= obj_end && trimmed.find('[').is_none_or(|arr| obj_start < arr) {
            if let Ok(row) = serde_json::from_str::<RawVerdict>(&trimmed[obj_start..=obj_end]) {
                return Ok(vec![to_verdict(row)]);
            }
        }
    }
    let slice = match (trimmed.find('['), trimmed.rfind(']')) {
        (Some(start), Some(end)) if start <= end => &trimmed[start..=end],
        _ => {
            if let (Some(obj_start), Some(obj_end)) = (trimmed.find('{'), trimmed.rfind('}')) {
                if obj_start <= obj_end {
                    let row: RawVerdict = serde_json::from_str(&trimmed[obj_start..=obj_end])
                        .map_err(|e| format!("невалидный JSON сверки: {e}"))?;
                    return Ok(vec![to_verdict(row)]);
                }
            }
            return Err("в ответе сверки нет JSON-ответа".to_owned());
        }
    };
    let parsed: Vec<RawVerdict> =
        serde_json::from_str(slice).map_err(|e| format!("невалидный JSON сверки: {e}"))?;
    Ok(parsed.into_iter().map(to_verdict).collect())
}

/// Часть цитаты входит в окно дословно (после нормализации) либо не меньше 80 % её слов
/// идут одним непрерывным фрагментом.
fn quote_part_in_window(norm_part: &str, norm_window: &str, window_stems: &[String]) -> bool {
    debug_assert!(!norm_part.is_empty());
    if norm_window.contains(norm_part) {
        return true;
    }
    let quote_stems: Vec<String> = norm_part.split_whitespace().map(text::stem_token).collect();
    // Длина наибольшего общего непрерывного фрагмента по основам слов.
    let mut best = 0usize;
    let width = window_stems.len() + 1;
    let mut prev = vec![0usize; width];
    let mut cur = vec![0usize; width];
    for stem in &quote_stems {
        cur[0] = 0;
        for (col, window_stem) in window_stems.iter().enumerate() {
            cur[col + 1] = if window_stem == stem {
                prev[col] + 1
            } else {
                0
            };
            best = best.max(cur[col + 1]);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    best * 5 >= quote_stems.len() * 4 && best >= 3
}

/// Цитата сверки опирается на окно, когда каждая её часть входит в его реплики: модель
/// соединяет пропуск многоточием, и обе половины обязаны быть дословными.
pub(super) fn quote_in_window_text(quote: &str, window_text: &str) -> bool {
    let norm_window = text::normalize(window_text);
    let window_stems: Vec<String> = norm_window
        .split_whitespace()
        .map(text::stem_token)
        .collect();
    let parts: Vec<String> = quote
        .split('…')
        .flat_map(|part| part.split("..."))
        .map(text::normalize)
        .filter(|part| !part.is_empty())
        .collect();
    !parts.is_empty()
        && parts
            .iter()
            .all(|part| quote_part_in_window(part, &norm_window, &window_stems))
}

#[cfg(test)]
pub(super) fn quote_in_window(
    quote: &str,
    window_turns: &[usize],
    utterances: &[Utterance],
) -> bool {
    quote_in_window_text(quote, &join_texts(window_turns, utterances))
}

/// Пост-аудит вердикта LLM: отказ верификатора окончателен (не перекрывается
/// эвристикой), а подтверждение дополнительно проверяется по цитате, числам, именам,
/// дословному сроку и отменам (P10). Вердикт без цитаты (детерминированный верификатор)
/// аудитом цитаты не проверяется.
pub(super) fn audit_verdict(
    item: &ParsedItem,
    kind: VerifyKind,
    eval: &ItemEval,
    window_turns: &[usize],
    verdict: &VerifyVerdict,
    ctx: &CheckCtx<'_>,
) -> Option<SummaryItem> {
    let utterances = ctx.transcript.utterances.as_slice();
    let known = ctx.known;
    let language = ctx.language;
    if !verdict.confirmed && !verdict.uncertain {
        return None;
    }
    let mut turns: Vec<usize> = verdict
        .turns
        .iter()
        .copied()
        .filter(|t| window_turns.contains(t) && *t < utterances.len())
        .filter(|&t| !utterances[t].text.trim().is_empty())
        .collect();
    if turns.is_empty() {
        turns = eval
            .source_turns
            .iter()
            .copied()
            .filter(|t| window_turns.contains(t))
            .collect();
    }
    if turns.is_empty() {
        turns = window_turns.to_vec();
    }
    if let Some(dt_idx) = eval.date_time_turn {
        if (window_turns.is_empty() || window_turns.contains(&dt_idx)) && !turns.contains(&dt_idx) {
            turns.push(dt_idx);
        }
    }
    text::top_relevant_turns(&mut turns, &item.text, utterances, MAX_SOURCE_TURNS);
    if turns.is_empty() {
        return None;
    }

    // После подтверждения оставляем структурный аудит чисел и отмен:
    // жёсткий фильтр имён до него резал валидные перефразы и фамилии.
    let audit_scope = if window_turns.is_empty() {
        turns.as_slice()
    } else {
        window_turns
    };
    let window_text = join_texts(audit_scope, utterances);
    let quote_grounded = verdict
        .quote
        .as_deref()
        .is_none_or(|quote| quote_in_window_text(quote, &window_text));
    let (confidence, confidence_note) = if verdict.uncertain {
        (Some(ItemConfidence::Low), verdict.note.clone())
    } else if quote_grounded {
        (Some(ItemConfidence::High), None)
    } else {
        (
            Some(ItemConfidence::Low),
            Some(match language {
                Language::En => "verifier quote not found in cited turns".to_owned(),
                _ => "цитата сверки не найдена в опорных репликах".to_owned(),
            }),
        )
    };
    let window_speakers: Vec<&str> = audit_scope
        .iter()
        .filter_map(|&i| utterances.get(i).map(|u| u.speaker.as_str()))
        .collect();
    let final_text = if kind == VerifyKind::Decision {
        strip_ungrounded_condition(&item.text, &window_text, &window_speakers)
    } else {
        item.text.clone()
    };
    if !numbers_supported_with_speakers(&final_text, &window_text, &window_speakers) {
        return None;
    }

    match kind {
        VerifyKind::Question => Some(SummaryItem {
            text: final_text,
            role: item.role,
            task: None,
            source_turns: turns,
            confidence,
            confidence_note,
        }),
        VerifyKind::AttributedClaim => {
            if verdict.uncertain
                && verdict.note.as_deref().is_some_and(|n| {
                    let nn = text::normalize(n);
                    ["нет в", "not mentioned", "not in"]
                        .iter()
                        .any(|m| text::contains_phrase_normalized(&nn, m))
                        || ["не упомянут", "отсутств"]
                            .iter()
                            .any(|m| text::contains_prefix_phrase_normalized(&nn, m))
                })
            {
                return None;
            }
            Some(SummaryItem {
                text: final_text,
                role: item.role,
                task: None,
                source_turns: turns,
                confidence,
                confidence_note,
            })
        }
        VerifyKind::Decision => {
            let topic = decision_topic(&final_text);
            let last = turns.iter().copied().max().unwrap_or(0);
            if cancelled_after(last, &eval.context, &topic, &final_text, utterances) {
                return None;
            }
            Some(SummaryItem {
                text: final_text,
                role: SectionRole::Decision,
                task: None,
                source_turns: turns,
                confidence,
                confidence_note,
            })
        }
        VerifyKind::Task => {
            let collapsed = crate::prompt::is_diarization_collapsed(utterances, ctx.preset);
            let turns_text = join_texts(&turns, utterances);
            let turns_speakers: Vec<&str> = if collapsed {
                Vec::new()
            } else {
                turns
                    .iter()
                    .filter_map(|&i| utterances.get(i).map(|u| u.speaker.as_str()))
                    .collect()
            };
            let task_stems = text::stem_set(&format!("{final_text} {turns_text}"));
            let takeover_turn = if collapsed {
                None
            } else {
                find_self_takeover_turn(&turns, window_turns, &task_stems, utterances)
            };
            if let Some(tk) = takeover_turn {
                if !turns.contains(&tk) {
                    if turns.len() >= MAX_SOURCE_TURNS {
                        if let Some(pos) =
                            turns.iter().position(|&t| Some(t) != eval.date_time_turn)
                        {
                            turns.remove(pos);
                        }
                    }
                    if turns.len() < MAX_SOURCE_TURNS {
                        turns.push(tk);
                        turns.sort_unstable();
                    }
                }
            }
            let speaker_hints: Vec<&str> = if collapsed {
                Vec::new()
            } else {
                window_speakers.clone()
            };
            let raw_task_assignee =
                extract::assignee_from_task_text(&final_text, &window_text, &speaker_hints, known);
            let mut named_fallback = raw_task_assignee
                .clone()
                .or_else(|| legal_party_from_text(&final_text, &window_text, utterances))
                .or_else(|| extract::vocative_assignee_in_turns(&turns, utterances, known));
            if named_fallback
                .as_deref()
                .is_some_and(|a| text::normalize(a) == "я")
            {
                named_fallback = None;
            }
            let ya_valid = || {
                !collapsed
                    && named_fallback.is_none()
                    && ya_self_committed(&turns, window_turns, utterances)
            };
            let validate_candidate = |raw: &str, txt: &str, spk: &[&str]| -> Option<String> {
                let clean =
                    strip_turn_prefix(raw.trim().trim_matches(['*', '"', '«', '»', '.']).trim());
                if text::normalize(clean) == "я" {
                    return ya_valid().then(|| "Я".to_owned());
                }
                let spk_scope: &[&str] = if collapsed { &[] } else { spk };
                validate_assignee(raw, txt, spk_scope, known)
                    .or_else(|| legal_party_from_text(clean, &window_text, utterances))
            };
            let assignee = if let Some(tk) = takeover_turn {
                resolve_takeover_assignee(tk, utterances, known)
            } else {
                let mut neighbor_vocatives = turns.clone();
                for &w in window_turns {
                    if neighbor_vocatives.contains(&w) {
                        continue;
                    }
                    let Some(u) = utterances.get(w) else {
                        continue;
                    };
                    if turns.iter().any(|&t| {
                        w < t
                            && t - w <= 2
                            && ((t - w == 1 && u.text.split_whitespace().count() <= 3)
                                || task_stems
                                    .intersection(&text::stem_set(&u.text))
                                    .any(|s| s.chars().count() >= 4))
                    }) {
                        neighbor_vocatives.push(w);
                    }
                }
                verdict
                    .assignee
                    .as_deref()
                    .and_then(|raw| validate_candidate(raw, &window_text, &window_speakers))
                    // Черновой исполнитель принимается, только если назван в репликах вердикта:
                    // пустой ответ сверки по исполнителю не подменяется догадкой карты.
                    .or_else(|| {
                        item.task
                            .as_ref()
                            .and_then(|t| t.assignee.as_deref())
                            .and_then(|raw| validate_candidate(raw, &turns_text, &turns_speakers))
                    })
                    .or_else(|| named_fallback.clone())
                    .or_else(|| {
                        extract::vocative_assignee_in_turns(&neighbor_vocatives, utterances, known)
                            .filter(|a| {
                                text::normalize(a) != "я" && !extract::is_placeholder_name(a)
                            })
                    })
                    .or_else(|| {
                        raw_task_assignee.filter(|a| text::normalize(a) != "я" || ya_valid())
                    })
            };
            let (due_out, due_turn) = deadline::reconcile_in_window(
                &[
                    verdict.deadline.as_deref(),
                    item.task.as_ref().and_then(|t| t.deadline.as_deref()),
                ],
                &final_text,
                utterances,
                &turns,
                window_turns,
            );
            if let Some(dt) = due_turn {
                if !turns.contains(&dt) && turns.len() < MAX_SOURCE_TURNS {
                    turns.push(dt);
                    turns.sort_unstable();
                }
            }
            Some(SummaryItem {
                text: final_text,
                role: SectionRole::Task,
                task: Some(TaskMeta {
                    assignee,
                    deadline: due_out.deadline,
                    deadline_source: due_out.source,
                }),
                source_turns: turns,
                confidence,
                confidence_note,
            })
        }
    }
}

fn ya_self_committed(turns: &[usize], window_turns: &[usize], utterances: &[Utterance]) -> bool {
    let scope = if turns.is_empty() {
        window_turns
    } else {
        turns
    };
    scope
        .iter()
        .filter_map(|&idx| utterances.get(idx))
        .filter(|u| text::normalize(&u.speaker) == "я")
        .any(|u| extract::has_first_person_commitment(&u.text))
}

fn legal_party_from_text(
    text_or_assignee: &str,
    window_text: &str,
    utterances: &[Utterance],
) -> Option<String> {
    let first_word = text_or_assignee
        .split_whitespace()
        .next()?
        .trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
    let norm = text::normalize(first_word);
    if !extract::is_singular_addressed_party(&norm) {
        return None;
    }
    let norm_win = text::normalize(window_text);
    let has_direct = norm_win
        .split_whitespace()
        .any(|w| extract::person_matches(w, first_word));
    let opposite_in_win = (norm.starts_with("ист")
        && (text::contains_prefix_phrase_normalized(&norm_win, "ответчик")
            || text::contains_prefix_phrase_normalized(&norm_win, "ответчиц")))
        || (norm.starts_with("ответ")
            && (text::contains_prefix_phrase_normalized(&norm_win, "истец")
                || text::contains_prefix_phrase_normalized(&norm_win, "истц")
                || text::contains_prefix_phrase_normalized(&norm_win, "истиц")));
    let second_person_addr = ["вы", "вам", "вас", "ваш"]
        .iter()
        .any(|m| text::contains_phrase_normalized(&norm_win, m));
    let in_transcript = utterances.iter().any(|u| {
        u.speaker
            .split_whitespace()
            .chain(u.text.split_whitespace())
            .any(|w| extract::person_matches(w, first_word))
    });
    (has_direct || (!opposite_in_win && second_person_addr && in_transcript))
        .then(|| first_word.to_owned())
}

fn join_texts(indices: &[usize], utterances: &[Utterance]) -> String {
    indices
        .iter()
        .filter_map(|&i| utterances.get(i).map(|u| u.text.as_str()))
        .collect::<Vec<_>>()
        .join(" ")
}

fn strip_turn_prefix(raw: &str) -> &str {
    if let Some((head, tail)) = raw.split_once('|') {
        let prefix = head
            .trim()
            .trim_start_matches('[')
            .trim_start_matches('#')
            .trim();
        if !prefix.is_empty() && prefix.chars().all(|c| c.is_ascii_digit()) {
            return tail.trim();
        }
    }
    raw
}

fn validate_assignee(
    raw: &str,
    window_text: &str,
    window_speakers: &[&str],
    known: &[String],
) -> Option<String> {
    let trimmed = raw.trim().trim_matches(['*', '"', '«', '»', '.']).trim();
    let clean = strip_turn_prefix(trimmed);
    if clean.is_empty() || is_absent_assignee(clean) || extract::is_placeholder_name(clean) {
        return None;
    }
    extract::validate_assignee_in_window(clean, window_text, window_speakers, known)
        .filter(|resolved| !extract::is_placeholder_name(resolved))
}

fn is_absent_assignee(val: &str) -> bool {
    matches!(
        text::normalize(val).as_str(),
        "не назначен"
            | "не назван"
            | "нет"
            | "null"
            | "not assigned"
            | "unassigned"
            | "no assignee"
            | "none"
    )
}

fn find_self_takeover_turn(
    turns: &[usize],
    window_turns: &[usize],
    task_stems: &std::collections::HashSet<String>,
    utterances: &[Utterance],
) -> Option<usize> {
    if let Some(&in_turns) = turns.iter().rev().find(|&&idx| {
        utterances
            .get(idx)
            .is_some_and(|u| extract::has_self_takeover(&u.text))
    }) {
        return Some(in_turns);
    }
    let max_turn = *turns.iter().max()?;
    for next in (max_turn + 1)..=(max_turn + 2) {
        if !window_turns.contains(&next) {
            continue;
        }
        let Some(u) = utterances.get(next) else {
            break;
        };
        if extract::has_self_takeover(&u.text) {
            return Some(next);
        }
        if u.text.split_whitespace().count() > 4 && task_stems.is_disjoint(&text::stem_set(&u.text))
        {
            break;
        }
    }
    None
}

// При явном перехвате («на меня») не откатываемся к именам прежних владельцев из ранних реплик.
fn resolve_takeover_assignee(
    take_idx: usize,
    utterances: &[Utterance],
    known: &[String],
) -> Option<String> {
    let taker = utterances.get(take_idx)?.speaker.trim();
    if text::normalize(taker) == "я" {
        return Some("Я".to_owned());
    }
    if !taker.is_empty() && !extract::is_placeholder_name(taker) {
        return Some(taker.to_owned());
    }
    take_idx
        .checked_sub(1)
        .filter(|&prev| {
            utterances
                .get(prev)
                .is_some_and(|pu| pu.speaker.trim() != taker)
        })
        .and_then(|prev| extract::vocative_assignee_in_turns(&[prev], utterances, known))
        .filter(|voc| text::normalize(voc) != "я" && !extract::is_placeholder_name(voc))
}
