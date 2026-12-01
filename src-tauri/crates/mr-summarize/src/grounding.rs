use std::collections::HashSet;

use crate::artifact::{SummaryItem, SummarySection, Warning};
use crate::parse::ParsedSummary;
use crate::preset::{self, Detail, Preset, SectionRole};
use crate::text::{self, Language, Transcript};

mod evidence;
mod merge;
mod rerank;
mod rules;
use rerank::NEURAL_PLAIN_MIN_PROB;
use rules::{decision_cue, hard_facts_supported};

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
        .any(|utterance| decision_cue(&utterance.text))
}

pub fn ground(
    parsed: &ParsedSummary,
    transcript: &Transcript,
    preset: &Preset,
    detail: Detail,
    language: Language,
    scorer: &mut dyn PairScorer,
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
    let neural_active = evals
        .iter()
        .flat_map(|sec| sec.iter())
        .any(|eval| eval.neural_applied);

    let checked = evidence::check(parsed, &evals, transcript, preset, &known, &mut warnings);
    let rejected_claims: HashSet<_> = parsed
        .sections
        .iter()
        .filter(|section| evidence::needs_support(section.role))
        .flat_map(|section| &section.items)
        .zip(&checked)
        .filter(|(_, output)| output.is_none())
        .map(|(item, _)| text::normalize(&item.text))
        .collect();

    let mut checked = checked.into_iter();
    let mut rejected = 0;

    for (section_index, section) in parsed.sections.iter().enumerate() {
        for (item_index, item) in section.items.iter().enumerate() {
            let eval = &evals[section_index][item_index];
            if eval.is_housekeeping {
                if evidence::needs_support(section.role) {
                    let _ = checked.next();
                }
                rejected += 1;
                continue;
            }

            let output = if evidence::needs_support(section.role) {
                let Some(output) = checked.next().flatten() else {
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
                    }
                } else {
                    if eval.neural_applied
                        && !transcript.utterances.is_empty()
                        && eval.max_prob < NEURAL_PLAIN_MIN_PROB
                    {
                        rejected += 1;
                        continue;
                    }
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
                    if !hard_facts_supported(&item.text, &known, &normalized_support) {
                        unverified += 1;
                    }
                    SummaryItem {
                        text: item.text.clone(),
                        role: section.role,
                        task: None,
                        source_turns: eval.source_turns.clone(),
                    }
                }
            };

            let ev = if eval.neural_applied {
                f64::from(eval.max_prob)
            } else {
                1.0
            };
            sections[section_index].push(Scored { item: output, ev });
        }
    }

    for (section, group) in parsed.sections.iter().zip(&mut sections) {
        merge::dedupe(group);
        if neural_active && matches!(section.role, SectionRole::Plain | SectionRole::Status) {
            group.sort_by(|a, b| b.ev.total_cmp(&a.ev));
        }
    }

    let model_items: usize = parsed.sections.iter().map(|s| s.items.len()).sum();
    if model_items == 0 {
        let fallback_added =
            merge::merge_fallback(&mut sections, &parsed.sections, transcript, preset);
        if fallback_added > 0 {
            push_once(&mut warnings, Warning::FallbackExtracted);
        }
    }

    let items_dropped = rejected + merge::cap(&mut sections, &parsed.sections, detail);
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

fn push_once(warnings: &mut Vec<Warning>, warning: Warning) {
    if !warnings.contains(&warning) {
        warnings.push(warning);
    }
}

#[cfg(test)]
mod tests;
