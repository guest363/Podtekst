use std::collections::{BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use crate::grounding::{Bm25Index, PairScorer};
use crate::prompt::{
    append_speakers, data_block, format_transcript_turns, new_nonce, sanitize_data,
};
use crate::text::{self, Language, Transcript};

pub const MAX_HISTORY_MESSAGES: usize = 6;
const MAX_HISTORY_CHARS: usize = 2_400;
const QA_TARGET_CONTEXT_CHARS: usize = 12_000;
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
    let total_non_empty = transcript
        .utterances
        .iter()
        .filter(|u| !u.text.trim().is_empty())
        .count();
    format_transcript_turns(
        transcript.utterances.iter().enumerate(),
        total_non_empty,
        "",
        false,
    )
    .chars()
    .count()
        > max_chars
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
        let (selected, anchors) = retrieve_turns(transcript, question, history, scorer);
        let mut turns_considered = selected.len();
        let mut body = format_transcript_turns(
            selected
                .iter()
                .map(|&idx| (idx, &transcript.utterances[idx])),
            turns_considered,
            "",
            false,
        );
        if body.chars().count() > max_chars {
            let (fitted, kept) = fit_whole_lines(body, max_chars, &anchors);
            body = fitted;
            turns_considered = kept;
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

fn line_turn_ids(line: &str) -> Vec<usize> {
    let mut ids = Vec::new();
    let mut rest = line;
    while let Some(pos) = rest.find("[#") {
        rest = &rest[pos + 2..];
        let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len > 0 {
            if let Ok(id) = rest[..digits_len].parse::<usize>() {
                ids.push(id);
            }
            rest = &rest[digits_len..];
        }
    }
    ids
}

/// Режет контекст только по границам реплик: в первую очередь выбрасываются
/// строки, наиболее далёкие от опорных реплик и менее релевантные якоря.
fn fit_whole_lines(body: String, max_chars: usize, anchors: &[usize]) -> (String, usize) {
    let lines: Vec<&str> = body.lines().collect();
    let anchor_rank: std::collections::HashMap<usize, usize> = anchors
        .iter()
        .enumerate()
        .map(|(rank, &idx)| (idx, rank))
        .collect();
    let mut scored: Vec<(usize, (u8, usize, usize), usize)> = lines
        .iter()
        .enumerate()
        .map(|(pos, line)| {
            let ids = line_turn_ids(line);
            let priority = if let Some(rank) = ids
                .iter()
                .filter_map(|id| anchor_rank.get(id))
                .copied()
                .min()
            {
                (0u8, rank, pos)
            } else {
                let dist = ids
                    .iter()
                    .flat_map(|id| anchors.iter().map(move |&a| a.abs_diff(*id)))
                    .min()
                    .unwrap_or(usize::MAX);
                (1u8, dist, pos)
            };
            (pos, priority, line.chars().count())
        })
        .collect();
    scored.sort_by_key(|&(_, priority, _)| priority);

    let mut kept: Vec<usize> = Vec::new();
    let mut len = 0usize;
    for &(pos, _, line_len) in &scored {
        let extra = line_len + usize::from(!kept.is_empty());
        if len + extra <= max_chars {
            kept.push(pos);
            len += extra;
        }
    }
    if kept.is_empty() {
        // Ни одна реплика целиком не влезла: пустой контекст хуже части самой важной.
        let best_pos = scored.first().map(|&(pos, _, _)| pos).unwrap_or(0);
        let best_line = lines.get(best_pos).copied().unwrap_or(body.as_str());
        return (best_line.chars().take(max_chars).collect(), 1);
    }
    kept.sort_unstable();
    let kept_count = kept.len();
    let out = kept
        .into_iter()
        .map(|pos| lines[pos])
        .collect::<Vec<_>>()
        .join("\n");
    (out, kept_count)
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
) -> (Vec<usize>, Vec<usize>) {
    let n = transcript.utterances.len();
    if n == 0 {
        return (Vec::new(), Vec::new());
    }
    let stems: Vec<HashSet<String>> = transcript
        .utterances
        .iter()
        .map(|u| {
            let mut s = text::stem_set(&u.text);
            s.extend(text::stem_set(&u.speaker));
            s
        })
        .collect();
    let index = Bm25Index::build(&stems);

    let query_stems = text::stem_set(question);
    let score_for = |qs: &HashSet<String>| -> Vec<(usize, f64)> {
        let mut s: Vec<(usize, f64)> = stems
            .iter()
            .enumerate()
            .filter(|(i, st)| !st.is_empty() && !transcript.utterances[*i].text.trim().is_empty())
            .map(|(i, st)| (i, index.score(qs, st)))
            .filter(|(_, sc)| *sc > 0.0)
            .collect();
        s.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        s.truncate(BM25_TOP_K);
        s
    };

    let mut scored = score_for(&query_stems);
    // Подмешиваем предыдущий вопрос только если текущий (например «а подробнее?») ничего не нашёл сам.
    if scored.is_empty() {
        if let Some(prev_user) = history.iter().rev().find(|m| m.role == "user") {
            let mut combined = query_stems;
            combined.extend(text::stem_set(&prev_user.content));
            scored = score_for(&combined);
        }
    }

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
    for &idx in &anchors {
        let from = idx.saturating_sub(1);
        let to = (idx + 1).min(n - 1);
        for k in from..=to {
            if !transcript.utterances[k].text.trim().is_empty() {
                window.insert(k);
            }
        }
    }
    (window.into_iter().collect(), anchors)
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
    let mut add_range = |start: usize, end: usize| {
        if total_turns == 0 || start > end {
            return;
        }
        let last = end.min(total_turns - 1);
        for idx in start..=last {
            if seen.insert(idx) {
                out.push(idx);
            }
        }
    };
    let parse_idx = |value: &str| value.trim().trim_start_matches('#').parse::<usize>().ok();
    let bytes = answer.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let open = bytes[i];
        if open == b'[' || open == b'(' {
            let close = if open == b'[' { b']' } else { b')' };
            if let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == close) {
                let inner = &answer[i + 1..i + 1 + rel_end];
                if is_citation_group(inner) {
                    let compact = inner
                        .replace(" - ", "-")
                        .replace(" – ", "–")
                        .replace(" — ", "—");
                    for part in compact.split([',', ';', ' ']) {
                        let part = part.trim().trim_matches('.');
                        if part.is_empty() {
                            continue;
                        }
                        if let Some(sep) =
                            ['–', '—', '-'].into_iter().find(|sep| part.contains(*sep))
                        {
                            if let Some((left, right)) = part.split_once(sep) {
                                if let (Some(start), Some(end)) =
                                    (parse_idx(left), parse_idx(right))
                                {
                                    add_range(start, end);
                                } else {
                                    // `#3-#5-#7`: диапазон не разбирается, берём каждый индекс.
                                    part.split(['–', '—', '-'])
                                        .filter_map(parse_idx)
                                        .for_each(|idx| add_range(idx, idx));
                                }
                            }
                            continue;
                        }
                        if let Some(idx) = parse_idx(part) {
                            add_range(idx, idx);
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
    const PREFIXES: [&str; 6] = [
        "опорные реплики:",
        "опорные фрагменты:",
        "источники:",
        "реплики:",
        "references:",
        "sources:",
    ];
    let mut lines: Vec<String> = Vec::new();
    for raw_line in answer.lines() {
        let trimmed = raw_line.trim();
        // Строку с префиксом выкидываем только если после него одни ссылки:
        // «Источники: договор подписан в мае» — содержательный ответ.
        let citation_only = PREFIXES.iter().any(|prefix| {
            let chars = prefix.chars().count();
            let head_len = trimmed
                .char_indices()
                .nth(chars)
                .map(|(i, _)| i)
                .unwrap_or(trimmed.len());
            let head = &trimmed[..head_len];
            if head.to_lowercase() != *prefix {
                return false;
            }
            let rest = strip_inline_refs(&trimmed[head_len..]);
            rest.trim()
                .trim_matches(|c: char| {
                    c.is_ascii_punctuation()
                        || c.is_whitespace()
                        || matches!(c, '—' | '–' | '…' | '•')
                })
                .is_empty()
        });
        if citation_only {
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
                    while out.ends_with([' ', ',', ';']) {
                        out.pop();
                    }
                    i += rel_end + 2;
                    while i < bytes.len() && matches!(bytes[i], b',' | b';') {
                        i += 1;
                    }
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

const KB_CHUNK_TARGET_WORDS: usize = 180;
const KB_CHUNK_MAX_CHARS: usize = 1_200;
const KB_CHUNK_OVERLAP_TURNS: usize = 2;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DialogueChunk {
    pub chunk_idx: usize,
    pub turn_start: usize,
    pub turn_end: usize,
    pub time_start: f64,
    pub time_end: f64,
    pub speakers: Vec<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbChunkRef {
    pub ref_id: usize,
    pub title: String,
    pub date: String,
    pub time_label: String,
    pub speakers: Vec<String>,
    pub text: String,
}

pub fn chunk_transcript(transcript: &Transcript) -> Vec<DialogueChunk> {
    let non_empty: Vec<(usize, &text::Utterance)> = transcript
        .utterances
        .iter()
        .enumerate()
        .filter(|(_, u)| !u.text.trim().is_empty())
        .collect();
    if non_empty.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut start = 0usize;
    while start < non_empty.len() {
        let mut end = start;
        let mut words = 0usize;
        let mut chars = 0usize;
        let mut text = String::new();
        let mut speakers: Vec<String> = Vec::new();
        while end < non_empty.len() {
            let (_, u) = non_empty[end];
            let line = format!("[{}]: {}", u.speaker, u.text.trim());
            let line_words = u.text.split_whitespace().count();
            let line_chars = line.chars().count() + usize::from(!text.is_empty());
            if end > start
                && (words + line_words > KB_CHUNK_TARGET_WORDS
                    || chars + line_chars > KB_CHUNK_MAX_CHARS)
            {
                break;
            }
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&line);
            words += line_words;
            chars += line_chars;
            if !u.speaker.trim().is_empty() && !speakers.iter().any(|s| s == &u.speaker) {
                speakers.push(u.speaker.clone());
            }
            end += 1;
        }
        let last = end - 1;
        chunks.push(DialogueChunk {
            chunk_idx: chunks.len(),
            turn_start: non_empty[start].0,
            turn_end: non_empty[last].0,
            time_start: non_empty[start].1.start,
            time_end: non_empty[last].1.end,
            speakers,
            text,
        });
        if end >= non_empty.len() {
            break;
        }
        start = end.saturating_sub(KB_CHUNK_OVERLAP_TURNS).max(start + 1);
    }
    chunks
}

pub fn build_kb_qa_prompt(question: &str, chunks: &[KbChunkRef]) -> (String, String) {
    let language = match text::language_of(question) {
        Language::Other => {
            let sample: String = chunks
                .iter()
                .take(4)
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            text::language_of(&sample)
        }
        lang => lang,
    };
    let nonce_turns: Vec<text::Utterance> = chunks
        .iter()
        .map(|c| text::Utterance {
            start: 0.0,
            end: 0.0,
            speaker: c.title.clone(),
            text: c.text.clone(),
        })
        .collect();
    let nonce = new_nonce(&nonce_turns);

    let mut data_body = String::new();
    for chunk in chunks {
        let compact =
            |value: &str| sanitize_data(&value.split_whitespace().collect::<Vec<_>>().join(" "));
        let speakers = chunk
            .speakers
            .iter()
            .map(|speaker| compact(speaker))
            .collect::<Vec<_>>()
            .join(", ");
        let clean_title = sanitize_data(&chunk.title);
        let clean_text = sanitize_data(&chunk.text);
        let clean_date = compact(&chunk.date);
        let clean_time = compact(&chunk.time_label);
        data_body.push_str(&format!(
            "[#{} | {} | {} {} | {}]\n{}\n\n",
            chunk.ref_id, clean_title, clean_date, clean_time, speakers, clean_text
        ));
    }

    let system = if language == Language::En {
        "You answer questions strictly based on the meeting excerpts inside <<<DATA_...>>>. \
         Every excerpt has a reference [#N | title | ...]. Cite supporting excerpts inline like [#1] or [#1, #2] after facts. \
         Be concise and direct. Never invent facts or reference numbers. \
         If the excerpts do not contain the answer, state clearly that it was not found in the archive."
            .to_string()
    } else {
        "Отвечай на вопросы строго по фрагментам встреч внутри <<<DATA_...>>>. \
         Каждый фрагмент помечен ссылкой [#N | встреча | ...]. После каждого факта указывай номер фрагмента в формате [#1] или [#1, #2]. \
         Различай спикеров [Имя]: ... — приписывай человеку только те задачи, которые он сам делал или планировал, а не отчёты других участников. \
         Не делай утверждений «не занимался X» — перечисляй только то, что есть во фрагментах. \
         Игнорируй нерелевантные фрагменты. Не повторяй одинаковые пункты. Никогда не копируй сырые реплики [Спикер]: ... и заголовки [#N | ...]. \
         Отвечай кратко, по делу, на языке вопроса. Не выдумывай факты и номера ссылок. \
         Если в найденных фрагментах нет ответа, прямо скажи, что в архиве об этом не упоминалось."
            .to_string()
    };

    let mut prompt = data_block(&nonce, data_body.trim_end());
    let clean_q = sanitize_data(question.trim());
    if language == Language::En {
        prompt.push_str("\nQuestion: ");
    } else {
        prompt.push_str("\nВопрос: ");
    }
    prompt.push_str(&clean_q);
    (system, prompt)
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
        assert_eq!(
            extract_citations("Тройной [#3-#5-#7] и обычный [#2–#4].", 60),
            vec![3, 5, 7, 2, 4]
        );

        let fallback = build_qa_plan(&long, "несуществующееслово", &[], 800, &mut reranker);
        assert_eq!(fallback.mode, QaContextMode::Retrieved);
        assert!(fallback.prompt.contains("[#0 | "));
        assert!(fallback.prompt.contains("[#59 | "));
    }

    fn data_body(prompt: &str) -> &str {
        let begin = prompt.find("_BEGIN>>>\n").unwrap() + "_BEGIN>>>\n".len();
        let end = begin + prompt[begin..].find("\n<<<DATA_").unwrap();
        &prompt[begin..end]
    }

    #[test]
    fn retrieved_context_cuts_only_whole_turns() {
        let long = sample_transcript(60);
        let mut reranker = NoReranker;
        let plan = build_qa_plan(&long, "лимит кэша миграция", &[], 120, &mut reranker);
        assert_eq!(plan.mode, QaContextMode::Retrieved);
        let body = data_body(&plan.prompt);
        assert!(!body.is_empty());
        assert!(body.chars().count() <= 120);
        assert!(
            body.contains("[#30 | Спикер 1]:"),
            "опорная реплика потеряна при обрезке: {body}"
        );
        assert_eq!(plan.turns_considered, body.lines().count());
        for line in body.lines() {
            assert!(
                line.starts_with("[#") && line.ends_with('.'),
                "обрезанная реплика: {line}"
            );
        }
    }

    #[test]
    fn oversized_single_turn_still_yields_context() {
        let mut short = sample_transcript(1);
        short.utterances[0].text = "Слово ".repeat(200);
        let mut reranker = NoReranker;
        let plan = build_qa_plan(&short, "что-то", &[], 100, &mut reranker);
        assert_eq!(plan.mode, QaContextMode::Retrieved);
        let body = data_body(&plan.prompt);
        assert!(!body.is_empty());
        assert!(body.chars().count() <= 100);
    }

    #[test]
    fn strip_citation_markers_cleans_inline_and_trailing() {
        let input = "Решили [#12] , обновить [план] [#1, #2] .\n\
                     Детали (#4) и диапазон [#1–#3]  согласованы.\n\
                     Источники: договор подписан в мае.\n\
                     Опорные реплики: —\n\
                     Опорные реплики: [#1, #2, #12]\n\
                     Sources: [#4]";
        let expected =
            "Решили, обновить [план].\nДетали и диапазон согласованы.\nИсточники: договор подписан в мае.";
        assert_eq!(strip_citation_markers(input), expected);
    }

    #[test]
    fn max_context_chars_caps_at_target() {
        assert_eq!(max_context_chars(0), 4_096);
        assert_eq!(max_context_chars(4_096), 4_096);
        assert_eq!(max_context_chars(6_000), 4_832);
        assert_eq!(max_context_chars(16_384), 12_000);
        assert_eq!(max_context_chars(32_768), 12_000);
    }

    #[test]
    fn chunk_transcript_overlaps_and_skips_empty() {
        let mut tr = sample_transcript(30);
        tr.utterances[1].text = "   ".to_string();
        let chunks = chunk_transcript(&tr);
        assert!(chunks.len() >= 2);
        assert_eq!(chunks[0].chunk_idx, 0);
        assert_eq!(chunks[0].turn_start, 0);
        assert_eq!(chunks.last().unwrap().turn_end, 29);
        assert!(chunks[1].turn_start <= chunks[0].turn_end);
        assert!(chunks
            .iter()
            .all(|c| c.text.chars().count() <= KB_CHUNK_MAX_CHARS && !c.speakers.is_empty()));
    }

    #[test]
    fn build_kb_qa_prompt_wraps_data_and_nonce() {
        let refs = vec![KbChunkRef {
            ref_id: 1,
            title: "sync-sample".to_string(),
            date: "2026-01-10 10:00".to_string(),
            time_label: "00:15".to_string(),
            speakers: vec!["Спикер 1".to_string()],
            text: "[Спикер 1]: Решили обновить кэш.".to_string(),
        }];
        let (sys1, p1) = build_kb_qa_prompt("Что решили по кэшу?", &refs);
        let (_, p2) = build_kb_qa_prompt("Что решили по кэшу?", &refs);
        assert_eq!(p1, p2);
        assert!(sys1.contains("[#1]"));
        assert!(p1.contains("<<<DATA_") && p1.contains("[#1 | sync-sample |"));
        assert!(p1.ends_with("Вопрос: Что решили по кэшу?"));
    }
}
