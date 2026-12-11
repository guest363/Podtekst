use std::collections::{BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use crate::grounding::{Bm25Index, PairScorer};
use crate::prompt::{
    append_speakers, data_block, format_transcript_turns, new_nonce, sanitize_data,
};
use crate::text::{self, Language, Transcript};

pub const MAX_HISTORY_MESSAGES: usize = 6;
const MAX_HISTORY_CHARS: usize = 2_400;
const QA_TARGET_CONTEXT_CHARS: usize = 6_000;
const BM25_TOP_K: usize = 24;
const RERANK_TOP_K: usize = 6;
const BM25_ONLY_TOP_K: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QaMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QaContextMode {
    Full,
    Retrieved,
}

impl QaContextMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Retrieved => "retrieved",
        }
    }
}

#[derive(Debug, Clone)]
pub struct QaPlan {
    pub mode: QaContextMode,
    pub system: String,
    pub prompt: String,
    pub turns_considered: usize,
    pub nonce: String,
}

/// Оценочный лимит символов контекста встречи для Q&A:
/// ограничиваем ~6000 символами (~2–2.5K токенов), чтобы prefill был быстрым
/// даже на длинных встречах (через BM25 + реранкер вместо скармливания 15K токенов).
pub fn max_context_chars(n_ctx: u32) -> usize {
    let usable_tokens = n_ctx.saturating_sub(3_584).max(2_048) as usize;
    usable_tokens.saturating_mul(2).min(QA_TARGET_CONTEXT_CHARS)
}

pub fn needs_retrieval(transcript: &Transcript, max_chars: usize) -> bool {
    let mut est = 0usize;
    for u in &transcript.utterances {
        let text = u.text.trim();
        if text.is_empty() {
            continue;
        }
        est += u.speaker.chars().count() + text.chars().count() + 12;
        if est > max_chars {
            return true;
        }
    }
    false
}

pub fn build_qa_plan(
    transcript: &Transcript,
    question: &str,
    history: &[QaMessage],
    max_chars: usize,
    scorer: &mut dyn PairScorer,
) -> QaPlan {
    let language = match text::language_of(question) {
        Language::Other => {
            let sample: String = transcript
                .utterances
                .iter()
                .take(12)
                .map(|u| u.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            text::language_of(&sample)
        }
        lang => lang,
    };
    let nonce = new_nonce(&transcript.utterances);
    let total_non_empty = transcript
        .utterances
        .iter()
        .filter(|u| !u.text.trim().is_empty())
        .count();

    let full_body = format_transcript_turns(
        transcript.utterances.iter().enumerate(),
        total_non_empty,
        "",
        false,
    );

    let (mode, data_body, turns_considered) = if full_body.chars().count() <= max_chars {
        (QaContextMode::Full, full_body, total_non_empty)
    } else {
        let selected = retrieve_turns(transcript, question, history, scorer);
        let turns_considered = selected.len();
        let mut body = format_transcript_turns(
            selected
                .iter()
                .map(|&idx| (idx, &transcript.utterances[idx])),
            turns_considered,
            "",
            false,
        );
        if body.chars().count() > max_chars {
            body = body.chars().take(max_chars).collect();
        }
        (QaContextMode::Retrieved, body, turns_considered)
    };

    let system = build_system_prompt(language);
    // Стабильный префикс (участники + блок расшифровки) идёт первым,
    // чтобы llama-server переиспользовал KV-кэш через cache_prompt между вопросами.
    let mut prompt = String::with_capacity(data_body.len() + 1024);
    append_speakers(&mut prompt, &transcript.utterances, language);
    prompt.push_str(&data_block(&nonce, &data_body));

    append_history(&mut prompt, history, language);
    let clean_q = sanitize_data(question.trim());
    if language == Language::En {
        prompt.push_str("\nQuestion: ");
    } else {
        prompt.push_str("\nВопрос: ");
    }
    prompt.push_str(&clean_q);

    QaPlan {
        mode,
        system,
        prompt,
        turns_considered,
        nonce,
    }
}

fn build_system_prompt(language: Language) -> String {
    if language == Language::En {
        "You answer questions strictly based on the meeting transcript inside <<<DATA_...>>>. \
         Every turn has an index [#N | speaker]. Cite supporting turns inline like [#12] or [#12, #15] after facts. \
         Be concise and direct. Never invent facts or turn numbers. \
         If the transcript does not contain the answer, state clearly that it was not discussed in this recording."
            .to_string()
    } else {
        "Отвечай на вопросы строго по расшифровке встречи внутри <<<DATA_...>>>. \
         Каждая реплика помечена индексом [#N | спикер]. После фактов указывай опорные реплики в формате [#12] или [#12, #15]. \
         Отвечай кратко, по делу, на языке вопроса. Не выдумывай факты и номера реплик. \
         Если в расшифровке нет ответа, прямо скажи, что в этой записи об этом не упоминалось."
            .to_string()
    }
}

fn append_history(out: &mut String, history: &[QaMessage], language: Language) {
    let recent: Vec<&QaMessage> = history
        .iter()
        .filter(|m| !m.content.trim().is_empty() && matches!(m.role.as_str(), "user" | "assistant"))
        .rev()
        .take(MAX_HISTORY_MESSAGES)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if recent.is_empty() {
        return;
    }
    out.push_str(if language == Language::En {
        "\nPrevious dialogue:\n"
    } else {
        "\nПредыдущий диалог:\n"
    });
    let mut used = 0usize;
    for msg in recent {
        let label = match (msg.role.as_str(), language) {
            ("user", Language::En) => "User",
            ("user", _) => "Пользователь",
            (_, Language::En) => "Assistant",
            _ => "Ассистент",
        };
        let clean = sanitize_data(msg.content.trim());
        let line = format!("{label}: {clean}\n");
        let len = line.chars().count();
        if used + len > MAX_HISTORY_CHARS {
            break;
        }
        used += len;
        out.push_str(&line);
    }
}

fn retrieve_turns(
    transcript: &Transcript,
    question: &str,
    history: &[QaMessage],
    scorer: &mut dyn PairScorer,
) -> Vec<usize> {
    let n = transcript.utterances.len();
    if n == 0 {
        return Vec::new();
    }
    let stems: Vec<HashSet<String>> = transcript
        .utterances
        .iter()
        .map(|u| text::stem_set(&u.text))
        .collect();
    let index = Bm25Index::build(&stems);

    let mut query_stems = text::stem_set(question);
    // Для короткого уточняющего вопроса подмешиваем ключевые слова предыдущего вопроса.
    if query_stems.len() < 4 {
        if let Some(prev_user) = history.iter().rev().find(|m| m.role == "user") {
            query_stems.extend(text::stem_set(&prev_user.content));
        }
    }

    let mut scored: Vec<(usize, f64)> = stems
        .iter()
        .enumerate()
        .filter(|(i, s)| !s.is_empty() && !transcript.utterances[*i].text.trim().is_empty())
        .map(|(i, s)| (i, index.score(&query_stems, s)))
        .filter(|(_, sc)| *sc > 0.0)
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(BM25_TOP_K);

    let anchors: Vec<usize> = if scored.is_empty() {
        // Fallback: первые и последние непустые реплики, если лексического совпадения нет.
        let non_empty: Vec<usize> = (0..n)
            .filter(|&i| !transcript.utterances[i].text.trim().is_empty())
            .collect();
        if non_empty.len() <= BM25_ONLY_TOP_K {
            non_empty
        } else {
            let head = BM25_ONLY_TOP_K / 2;
            let tail = BM25_ONLY_TOP_K - head;
            non_empty[..head]
                .iter()
                .chain(&non_empty[non_empty.len() - tail..])
                .copied()
                .collect()
        }
    } else if scorer.is_neural() {
        let texts: Vec<String> = scored
            .iter()
            .map(|(i, _)| {
                let u = &transcript.utterances[*i];
                format!("{}: {}", u.speaker, u.text)
            })
            .collect();
        let pairs: Vec<(&str, &str)> = texts.iter().map(|t| (question, t.as_str())).collect();
        match scorer.score_pairs(&pairs) {
            Ok(scores) if scores.len() == scored.len() => {
                let mut reranked: Vec<(usize, f32)> = scored
                    .iter()
                    .zip(scores)
                    .map(|((idx, _), sc)| (*idx, sc))
                    .collect();
                reranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                reranked
                    .into_iter()
                    .take(RERANK_TOP_K)
                    .map(|(idx, _)| idx)
                    .collect()
            }
            _ => scored
                .into_iter()
                .take(BM25_ONLY_TOP_K)
                .map(|(idx, _)| idx)
                .collect(),
        }
    } else {
        scored
            .into_iter()
            .take(BM25_ONLY_TOP_K)
            .map(|(idx, _)| idx)
            .collect()
    };

    // Расширяем каждый опорный индекс на ±1 соседнюю реплику для контекста диалога.
    let mut window = BTreeSet::new();
    for idx in anchors {
        let from = idx.saturating_sub(1);
        let to = (idx + 1).min(n - 1);
        for k in from..=to {
            if !transcript.utterances[k].text.trim().is_empty() {
                window.insert(k);
            }
        }
    }
    window.into_iter().collect()
}

fn is_citation_group(inner: &str) -> bool {
    inner.contains('#')
        && inner
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '#' | ',' | ' ' | '-' | '–' | '—' | ';'))
}

/// Извлекает уникальные валидные индексы реплик из ссылок вида `[#12]`, `[#12, #15]`, `[#3-#5]`.
pub fn extract_citations(answer: &str, total_turns: usize) -> Vec<usize> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let bytes = answer.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let open = bytes[i];
        if open == b'[' || open == b'(' {
            let close = if open == b'[' { b']' } else { b')' };
            if let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == close) {
                let inner = &answer[i + 1..i + 1 + rel_end];
                if is_citation_group(inner) {
                    let ib = inner.as_bytes();
                    let mut j = 0usize;
                    while j < ib.len() {
                        if ib[j] == b'#' {
                            let start = j + 1;
                            let mut end = start;
                            while end < ib.len() && ib[end].is_ascii_digit() {
                                end += 1;
                            }
                            if end > start {
                                if let Ok(idx) = inner[start..end].parse::<usize>() {
                                    if idx < total_turns && seen.insert(idx) {
                                        out.push(idx);
                                    }
                                }
                            }
                            j = end;
                        } else {
                            j += 1;
                        }
                    }
                    i += rel_end + 2;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

/// Убирает технические маркеры `[#12]`, `[#12, #15]` и хвостовую строку
/// «Опорные реплики: [...]», чтобы в тексте ответа не дублировались чипы UI.
pub fn strip_citation_markers(answer: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for raw_line in answer.lines() {
        let trimmed = raw_line.trim();
        let lower = trimmed.to_lowercase();
        if lower.starts_with("опорные реплики:")
            || lower.starts_with("источники:")
            || lower.starts_with("реплики:")
            || lower.starts_with("references:")
            || lower.starts_with("sources:")
        {
            continue;
        }
        let cleaned = strip_inline_refs(raw_line);
        let cleaned = cleaned.trim_end();
        if trimmed.is_empty() || !cleaned.trim().is_empty() {
            lines.push(cleaned.to_string());
        }
    }
    lines.join("\n").trim().to_string()
}

fn strip_inline_refs(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let open = bytes[i];
        if open == b'[' || open == b'(' {
            let close = if open == b'[' { b']' } else { b')' };
            if let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == close) {
                let inner = &line[i + 1..i + 1 + rel_end];
                if is_citation_group(inner) {
                    if out.ends_with(' ') {
                        out.pop();
                    }
                    i += rel_end + 2;
                    continue;
                }
            }
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    // Убираем двойные пробелы и пробелы перед знаками препинания.
    let mut compact = String::with_capacity(out.len());
    let mut prev_space = false;
    for ch in out.chars() {
        if ch == ' ' {
            if !prev_space {
                compact.push(ch);
            }
            prev_space = true;
        } else {
            if prev_space && matches!(ch, '.' | ',' | ';' | ':' | '!' | '?') {
                compact.pop();
            }
            compact.push(ch);
            prev_space = false;
        }
    }
    compact
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grounding::NoReranker;
    use crate::text::Utterance;

    fn sample_transcript(count: usize) -> Transcript {
        let utterances = (0..count)
            .map(|i| Utterance {
                start: (i * 5) as f64,
                end: (i * 5 + 4) as f64,
                speaker: if i % 2 == 0 {
                    "Спикер 1".to_string()
                } else {
                    "Спикер 2".to_string()
                },
                text: if i == count / 2 {
                    "Решили поднять лимит кэша до 16 гигабайт и завершить миграцию к пятнице."
                        .to_string()
                } else {
                    format!("Обычная реплика номер {i} про текущие задачи и статус.")
                },
            })
            .collect();
        Transcript { utterances }
    }

    #[test]
    fn full_vs_retrieved_and_citations() {
        let short = sample_transcript(6);
        let mut reranker = NoReranker;
        let plan = build_qa_plan(&short, "Что решили по кэшу?", &[], 20_000, &mut reranker);
        assert_eq!(plan.mode, QaContextMode::Full);
        assert!(plan.prompt.contains("[#3 | Спикер 2]:"));

        let long = sample_transcript(60);
        let plan_r = build_qa_plan(&long, "лимит кэша миграция", &[], 800, &mut reranker);
        assert_eq!(plan_r.mode, QaContextMode::Retrieved);
        assert!(plan_r.prompt.contains("[#30 | Спикер 1]:"));

        assert_eq!(
            extract_citations(
                "Задача #12 и PR #3 (см. #5): решили [#30] и [#2, #999], повтор [#30], детали (#4).",
                60
            ),
            vec![30, 2, 4]
        );

        let fallback = build_qa_plan(&long, "несуществующееслово", &[], 800, &mut reranker);
        assert_eq!(fallback.mode, QaContextMode::Retrieved);
        assert!(fallback.prompt.contains("[#0 | "));
        assert!(fallback.prompt.contains("[#59 | "));
    }

    #[test]
    fn strip_citation_markers_cleans_inline_and_trailing() {
        let input = "Решили [#12] , обновить [план] [#1, #2] .\n\
                     Детали (#4) и диапазон [#1–#3]  согласованы.\n\
                     Опорные реплики: [#1, #2, #12]\n\
                     Sources: [#4]";
        let expected = "Решили, обновить [план].\nДетали и диапазон согласованы.";
        assert_eq!(strip_citation_markers(input), expected);
    }

    #[test]
    fn max_context_chars_caps_at_target() {
        assert_eq!(max_context_chars(0), 4_096);
        assert_eq!(max_context_chars(4_096), 4_096);
        assert_eq!(max_context_chars(6_000), 4_832);
        assert_eq!(max_context_chars(16_384), 6_000);
        assert_eq!(max_context_chars(32_768), 6_000);
    }
}
