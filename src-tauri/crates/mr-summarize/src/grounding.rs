use std::collections::HashSet;

use crate::artifact::{ItemConfidence, SummaryItem, SummarySection, Warning};
use crate::parse::ParsedSummary;
use crate::preset::{self, Detail, Preset, SectionRole};
use crate::text::{self, Language, Transcript};

mod evidence;
mod merge;
mod rerank;
mod rules;
mod verify;
pub use rerank::rank_relevant_turns;
use rerank::{dialogue_window, ItemEval, NEURAL_PLAIN_MIN_PROB};
pub(crate) use rules::condition_supported;
pub(crate) use rules::find_date_time_turn;
pub(crate) use rules::numbers_supported_with_speakers;
pub(crate) use rules::numeric_tokens;
pub(crate) use rules::status_quo_revert;
use rules::{explicit_decision, hard_facts_supported, hard_facts_supported_with_speakers};
pub use verify::{
    parse_verdicts_json, ClaimVerifier, NoVerifier, VerifyCandidate, VerifyKind, VerifyVerdict,
};

/// Кросс-энкодерная или заглушечная оценка релевантности пар «утверждение — реплика».
pub trait PairScorer {
    fn is_neural(&self) -> bool {
        true
    }
    fn score_pairs(&mut self, pairs: &[(&str, &str)]) -> Result<Vec<f32>, String>;
}

/// Заглушка без локальной ONNX-модели: отключает нейросетевое ранжирование.
pub struct NoReranker;

impl PairScorer for NoReranker {
    fn is_neural(&self) -> bool {
        false
    }

    fn score_pairs(&mut self, pairs: &[(&str, &str)]) -> Result<Vec<f32>, String> {
        Ok(vec![0.0; pairs.len()])
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GroundedSummary {
    pub sections: Vec<SummarySection>,
    pub warnings: Vec<Warning>,
    pub items_dropped: usize,
    pub soft_claims_dropped: usize,
    pub parser_recovered: usize,
}

struct Scored {
    item: SummaryItem,
    ev: f64,
}

/// Наличие явного decision-cue в исходных репликах для флага `decision_missed`.
pub fn has_decision_cue(transcript: &Transcript) -> bool {
    transcript
        .utterances
        .iter()
        .any(|utterance| explicit_decision(&utterance.text))
}

pub fn ground(
    parsed: &ParsedSummary,
    transcript: &Transcript,
    preset: &Preset,
    detail: Detail,
    language: Language,
    scorer: &mut dyn PairScorer,
) -> GroundedSummary {
    let mut no_verifier = NoVerifier;
    ground_with_verifier(
        parsed,
        transcript,
        preset,
        detail,
        language,
        scorer,
        &mut no_verifier,
    )
}

pub fn ground_with_verifier(
    parsed: &ParsedSummary,
    transcript: &Transcript,
    preset: &Preset,
    detail: Detail,
    language: Language,
    scorer: &mut dyn PairScorer,
    verifier: &mut dyn ClaimVerifier,
) -> GroundedSummary {
    let mut warnings = parsed.warnings.clone();
    let mut unverified = 0usize;
    let mut sections: Vec<Vec<Scored>> = parsed.sections.iter().map(|_| Vec::new()).collect();
    let known = crate::extract::speaker_names(&transcript.utterances);

    let support = transcript
        .utterances
        .iter()
        .map(|u| format!("{} {}", u.speaker, u.text))
        .collect::<Vec<_>>()
        .join(" ");
    let normalized_support = text::normalize(&support);
    let stems: Vec<HashSet<String>> = transcript
        .utterances
        .iter()
        .map(|u| text::stem_set(&u.text))
        .collect();

    let evals = rerank::evaluate(parsed, transcript, preset, &stems, scorer);

    let check_ctx = evidence::CheckCtx {
        transcript,
        preset,
        language,
        known: &known,
    };
    let mut verified_map =
        evidence::verify_all(parsed, &evals, &check_ctx, verifier, &mut warnings);
    let rejected_claims: HashSet<_> = if verifier.is_active() {
        HashSet::new()
    } else {
        parsed
            .sections
            .iter()
            .enumerate()
            .filter(|(_, section)| evidence::needs_support(section.role))
            .flat_map(|(sec_idx, section)| {
                section
                    .items
                    .iter()
                    .enumerate()
                    .map(move |(item_idx, item)| ((sec_idx, item_idx), item))
            })
            .filter(|(key, _)| verified_map.get(key).is_none_or(Option::is_none))
            .map(|(_, item)| text::normalize(&item.text))
            .collect()
    };

    let mut rejected = 0;

    for (section_index, section) in parsed.sections.iter().enumerate() {
        for (item_index, item) in section.items.iter().enumerate() {
            let eval = &evals[section_index][item_index];
            let key = (section_index, item_index);
            if eval.is_housekeeping {
                rejected += 1;
                continue;
            }

            let output = if evidence::needs_support(section.role) {
                let Some(output) = verified_map.remove(&key).flatten() else {
                    rejected += 1;
                    continue;
                };
                output
            } else {
                if !preset.hide_empty
                    && crate::parse::is_absence_item(&section.id, section.role, &item.text)
                {
                    SummaryItem {
                        text: item.text.clone(),
                        role: section.role,
                        task: None,
                        source_turns: Vec::new(),
                        confidence: None,
                        confidence_note: None,
                    }
                } else {
                    let (mut checked_item, llm_verified) =
                        if let Some(entry) = verified_map.remove(&key) {
                            let Some(ok) = entry else {
                                rejected += 1;
                                continue;
                            };
                            (ok, true)
                        } else {
                            if eval.neural_applied
                                && !transcript.utterances.is_empty()
                                && eval.max_prob < NEURAL_PLAIN_MIN_PROB
                                && !eval.has_lexical_evidence
                            {
                                rejected += 1;
                                continue;
                            }
                            (
                                SummaryItem {
                                    text: item.text.clone(),
                                    role: section.role,
                                    task: None,
                                    source_turns: eval.source_turns.clone(),
                                    confidence: None,
                                    confidence_note: None,
                                },
                                false,
                            )
                        };
                    let claim = text::normalize(&item.text);
                    if rejected_claims.contains(&claim)
                        && !rules::reversal_signal(&claim)
                        && ![
                            "предложено",
                            "предложили",
                            "обсудили",
                            "обсуждали",
                            "пока не",
                            "suggested",
                            "proposed",
                            "discussed",
                        ]
                        .iter()
                        .any(|phrase| text::contains_phrase_normalized(&claim, phrase))
                    {
                        rejected += 1;
                        continue;
                    }
                    let window = dialogue_window(eval, item, &transcript.utterances);
                    let facts_ok = if window.is_empty() {
                        hard_facts_supported(&checked_item.text, &known, &normalized_support)
                    } else {
                        // Локальное окно исключает ложные совпадения имён и чисел из других частей длинной встречи.
                        let local_text = window
                            .iter()
                            .map(|&i| transcript.utterances[i].text.as_str())
                            .collect::<Vec<_>>()
                            .join(" ");
                        let local_speakers: Vec<&str> = window
                            .iter()
                            .map(|&i| transcript.utterances[i].speaker.as_str())
                            .collect();
                        if llm_verified {
                            // После LLM-сверки оставляем только структурную проверку чисел,
                            // чтобы валидные перефразы и англицизмы не забивали отчёт флагом Low.
                            numbers_supported_with_speakers(
                                &checked_item.text,
                                &local_text,
                                &local_speakers,
                            )
                        } else {
                            let local_norm = text::normalize(&local_text);
                            hard_facts_supported_with_speakers(
                                &checked_item.text,
                                &known,
                                &local_norm,
                                &local_speakers,
                            )
                        }
                    };
                    if !facts_ok {
                        unverified += 1;
                        checked_item.confidence = Some(ItemConfidence::Low);
                        checked_item
                            .confidence_note
                            .get_or_insert_with(|| match language {
                                Language::En => {
                                    "some named details were not verified verbatim in cited turns"
                                        .to_owned()
                                }
                                _ => "часть деталей не подтверждена дословно в опорных репликах"
                                    .to_owned(),
                            });
                    }
                    checked_item
                }
            };

            let mut output = output;
            let is_absence = !preset.hide_empty
                && crate::parse::is_absence_item(&section.id, section.role, &output.text);
            if !is_absence {
                calibrate_confidence(&mut output, eval, language);
            }

            let ev = if eval.neural_applied {
                f64::from(eval.max_prob)
            } else {
                1.0
            };
            sections[section_index].push(Scored { item: output, ev });
        }
    }

    let lexical_shared = !scorer.is_neural();
    for (section, group) in parsed.sections.iter().zip(&mut sections) {
        merge::dedupe(group, section.role, lexical_shared);
        if matches!(section.role, SectionRole::Plain | SectionRole::Status) {
            // В обзорных и статусных разделах сохраняем ход беседы по первой опорной реплике.
            group.sort_by_key(|s| s.item.source_turns.first().copied().unwrap_or(usize::MAX));
        }
    }
    merge::dedupe_status_sections(&mut sections, &parsed.sections, lexical_shared);
    merge::dedupe_neural(&mut sections, &parsed.sections, scorer);
    merge::dedupe_cross_section(&mut sections, &parsed.sections);

    let model_items: usize = parsed.sections.iter().map(|s| s.items.len()).sum();
    if model_items == 0 {
        let fallback_added =
            merge::merge_fallback(&mut sections, &parsed.sections, transcript, preset);
        if fallback_added > 0 {
            push_once(&mut warnings, Warning::FallbackExtracted);
        }
    }

    let items_dropped = rejected
        + merge::cap(
            &mut sections,
            &parsed.sections,
            detail,
            transcript.total_chars(),
            transcript.utterances.len(),
        );
    if unverified > 0 {
        push_once(&mut warnings, Warning::FactUnverified);
    }
    if parsed.parser_recovered > 0 {
        push_once(&mut warnings, Warning::ParserRecovered);
    }

    let ordered: Vec<SummarySection> = parsed
        .sections
        .iter()
        .zip(sections)
        .filter_map(|(spec, items)| {
            if items.is_empty() {
                return None;
            }
            Some(SummarySection {
                id: spec.id.clone(),
                title: preset::section(preset, &spec.id)
                    .map(|s| {
                        if language == Language::En {
                            s.title_en.as_ref()
                        } else {
                            s.title_ru.as_ref()
                        }
                    })
                    .unwrap_or(spec.title.as_str())
                    .to_owned(),
                role: spec.role,
                items: items.into_iter().map(|s| s.item).collect(),
            })
        })
        .collect();

    GroundedSummary {
        sections: ordered,
        warnings,
        items_dropped,
        soft_claims_dropped: 0,
        parser_recovered: parsed.parser_recovered,
    }
}

fn calibrate_confidence(item: &mut SummaryItem, eval: &ItemEval, language: Language) {
    if item.confidence.is_some() {
        return;
    }
    if item.source_turns.is_empty() {
        item.confidence = Some(ItemConfidence::Low);
        item.confidence_note = Some(match language {
            Language::En => "no direct turn anchor in transcript".to_owned(),
            _ => "нет точной привязки к реплике стенограммы".to_owned(),
        });
    } else if eval.neural_applied && eval.max_prob < 0.22 {
        item.confidence = Some(ItemConfidence::Low);
        item.confidence_note = Some(match language {
            Language::En => "moderate transcript support — worth verifying".to_owned(),
            _ => "умеренная опора на реплики — стоит перепроверить".to_owned(),
        });
    } else {
        item.confidence = Some(ItemConfidence::High);
        item.confidence_note = None;
    }
}

/// Готовит только повествовательные секции (`Plain`/`Status`) чанка для `reduce`
/// за O(чанк): отсекает оргшум и битые ссылки без повторного заземления всего транскрипта.
pub fn render_parsed_narrative(
    parsed: &ParsedSummary,
    preset: &Preset,
    max_turns: usize,
    language: Language,
) -> String {
    let mut out = String::new();
    for section in &parsed.sections {
        if !matches!(section.role, SectionRole::Plain | SectionRole::Status) {
            continue;
        }
        let items: Vec<_> = section
            .items
            .iter()
            .filter(|item| {
                !preset.ignore_chatter || !crate::noise::is_housekeeping_item(&item.text)
            })
            .collect();
        if items.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        let title = preset::section(preset, &section.id)
            .map(|s| {
                if language == Language::En {
                    s.title_en.as_ref()
                } else {
                    s.title_ru.as_ref()
                }
            })
            .unwrap_or(section.title.as_str());
        out.push_str("## ");
        out.push_str(title);
        out.push('\n');
        for item in items {
            out.push_str("- ");
            out.push_str(item.text.trim());
            let valid_refs: Vec<usize> = item
                .evidence
                .iter()
                .copied()
                .filter(|&i| i < max_turns)
                .take(3)
                .collect();
            if !valid_refs.is_empty() {
                out.push_str(" [");
                for (i, turn) in valid_refs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push('#');
                    out.push_str(&turn.to_string());
                }
                out.push(']');
            }
            out.push('\n');
        }
    }
    out
}

/// Форматирует заземлённые секции чанка в чистый Markdown с цитатами `[#i]`
/// для входа в `reduce`, чтобы свёртка не видела шум и выдумки из сырого map.
pub fn render_partial(sections: &[SummarySection], language: Language) -> String {
    let mut out = String::new();
    for section in sections {
        if section.items.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("## ");
        out.push_str(&section.title);
        out.push('\n');
        for item in &section.items {
            out.push_str("- ");
            out.push_str(item.text.trim());
            if let Some(task) = item.task.as_ref() {
                if language == Language::En {
                    let who = task.assignee.as_deref().unwrap_or("not assigned");
                    let due = task.deadline.as_deref().unwrap_or("no deadline");
                    out.push_str(&format!("; Who: {who}; Due: {due}"));
                } else {
                    let who = task.assignee.as_deref().unwrap_or("не назначен");
                    let due = task.deadline.as_deref().unwrap_or("срок не назван");
                    out.push_str(&format!("; Кто: {who}; Срок: {due}"));
                }
            }
            if !item.source_turns.is_empty() {
                out.push_str(" [");
                for (i, turn) in item.source_turns.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push('#');
                    out.push_str(&turn.to_string());
                }
                out.push(']');
            }
            out.push('\n');
        }
    }
    out
}

fn push_once(warnings: &mut Vec<Warning>, warning: Warning) {
    if !warnings.contains(&warning) {
        warnings.push(warning);
    }
}

#[cfg(test)]
mod tests;
