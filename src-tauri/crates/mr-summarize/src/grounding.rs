use std::collections::HashSet;

use crate::artifact::{SummaryItem, SummarySection, Warning};
use crate::parse::ParsedSummary;
use crate::preset::{self, Detail, Preset};
use crate::prompt::Prompt;
use crate::text::{self, Language, Transcript};

mod evidence;
mod merge;
mod rules;
use rules::{decision_cue, hard_facts_supported};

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

/// Есть ли в источнике явный decision-cue: нужен для `decision_missed`
/// retry/flag без дублирования таблицы cue в mr-app.
/// Cue ищется по каждой реплике отдельно: отрицание в одной («пока не решили»)
/// не выключает решения, сформулированные в другой.
pub fn has_decision_cue(transcript: &Transcript) -> bool {
    transcript
        .utterances
        .iter()
        .any(|utterance| decision_cue(&utterance.text))
}

pub fn ground<E>(
    parsed: &ParsedSummary,
    transcript: &Transcript,
    preset: &Preset,
    detail: Detail,
    language: Language,
    review: impl FnMut(Prompt, u32) -> Result<Option<String>, E>,
) -> Result<GroundedSummary, E> {
    let mut warnings = parsed.warnings.clone();
    let mut unverified = 0usize;
    let mut sections: Vec<Vec<Scored>> = parsed.sections.iter().map(|_| Vec::new()).collect();
    let known = crate::extract::speaker_names(&transcript.utterances);
    // Собираем опору и стемы один раз: иначе каждый пункт заново склеивал и
    // нормализовал весь транскрипт.
    let support = transcript
        .utterances
        .iter()
        .map(|u| format!("{} {}", u.speaker, u.text))
        .collect::<Vec<_>>()
        .join(" ");
    let normalized_support = text::normalize(&support);
    let checked = evidence::check(parsed, transcript, &known, &mut warnings, review)?;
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
        for item in &section.items {
            let output = if evidence::needs_support(section.role) {
                let Some(output) = checked.next().flatten() else {
                    rejected += 1;
                    continue;
                };
                output
            } else {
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
                }
            };
            sections[section_index].push(Scored {
                item: output,
                ev: 1.0,
            });
        }
    }

    for group in &mut sections {
        merge::dedupe(group);
    }

    // Fallback — только если модель не вернула ни одного пункта: иначе сырые
    // реплики ASR подмешиваются в готовый текст и ломают читаемость.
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
                id: spec.id.to_owned(),
                title: preset::section(preset, spec.id)
                    .map(|s| {
                        if language == Language::En {
                            s.title_en
                        } else {
                            s.title_ru
                        }
                    })
                    .unwrap_or(spec.title.as_str())
                    .to_owned(),
                role: spec.role,
                items: items.into_iter().map(|s| s.item).collect(),
            })
        })
        .collect();

    Ok(GroundedSummary {
        sections: ordered,
        warnings,
        items_dropped,
        soft_claims_dropped: 0,
        parser_recovered: parsed.parser_recovered,
    })
}

fn push_once(warnings: &mut Vec<Warning>, warning: Warning) {
    if !warnings.contains(&warning) {
        warnings.push(warning);
    }
}

#[cfg(test)]
mod tests;
