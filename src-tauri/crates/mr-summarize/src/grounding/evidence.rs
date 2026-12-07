use std::collections::{HashMap, HashSet};

use crate::artifact::{ItemConfidence, SummaryItem, TaskMeta, Warning};
use crate::extract::{self, TaskKind};
use crate::parse::{ParsedItem, ParsedSummary};
use crate::preset::{Preset, ProtocolMode, SectionRole};
use crate::text::{self, Language, Transcript, Utterance};
use crate::{cues, deadline};

use super::push_once;
use super::rerank::{
    dialogue_window, ItemEval, MAX_SOURCE_TURNS, NEURAL_ACTION_MIN_PROB, NEURAL_PLAIN_MIN_PROB,
};
use super::rules::{
    confirmed_decision, decision_topic, hard_facts_supported_with_speakers,
    numbers_supported_with_speakers, verbatim_decision,
};
use super::verify::{audit_verdict, ClaimVerifier, VerifyCandidate, VerifyKind, MAX_VERIFY_BATCH};

pub(super) fn needs_support(role: SectionRole) -> bool {
    matches!(role, SectionRole::Decision | SectionRole::Task)
}

pub(super) struct CheckCtx<'a> {
    pub transcript: &'a Transcript,
    pub preset: &'a Preset,
    pub language: Language,
    pub known: &'a [String],
    pub stems: &'a [HashSet<String>],
}

struct PendingReview<'a> {
    key: (usize, usize),
    kind: VerifyKind,
    item: &'a ParsedItem,
    eval: &'a ItemEval,
    window: Vec<usize>,
}

/// При активном `ClaimVerifier` все решения, задачи, вопросы и именные утверждения
/// проходят LLM-сверку с пост-аудитом; fast-path работает без верификатора или при его сбое.
pub(super) fn verify_all(
    parsed: &ParsedSummary,
    evals: &[Vec<ItemEval>],
    ctx: &CheckCtx<'_>,
    verifier: &mut dyn ClaimVerifier,
    warnings: &mut Vec<Warning>,
) -> HashMap<(usize, usize), Option<SummaryItem>> {
    let utterances = &ctx.transcript.utterances;
    let preset = ctx.preset;
    let known = ctx.known;
    let stems = ctx.stems;

    type SeenSig = (HashSet<String>, HashSet<String>);
    let mut results: HashMap<(usize, usize), Option<SummaryItem>> = HashMap::new();
    let mut pending: Vec<PendingReview<'_>> = Vec::new();
    let mut seen_pending: HashSet<(usize, String)> = HashSet::new();
    let mut seen_stems: HashMap<usize, Vec<SeenSig>> = HashMap::new();
    let has_action_sections = preset.sections.iter().any(|s| needs_support(s.role));

    for (sec_idx, section) in parsed.sections.iter().enumerate() {
        let is_question_sec = matches!(section.id.as_str(), "questions" | "open_topics");
        for (item_idx, item) in section.items.iter().enumerate() {
            let eval = &evals[sec_idx][item_idx];
            let key = (sec_idx, item_idx);
            if eval.is_housekeeping {
                if needs_support(section.role) {
                    results.insert(key, None);
                }
                continue;
            }
            if !preset.hide_empty
                && crate::parse::is_absence_item(&section.id, section.role, &item.text)
            {
                if needs_support(section.role) {
                    results.insert(
                        key,
                        Some(SummaryItem {
                            text: item.text.clone(),
                            role: section.role,
                            task: None,
                            source_turns: Vec::new(),
                            confidence: None,
                            confidence_note: None,
                        }),
                    );
                }
                continue;
            }

            let kind = if needs_support(section.role) {
                if eval.neural_applied
                    && eval.max_prob < NEURAL_ACTION_MIN_PROB
                    && !(verifier.is_active() && eval.has_lexical_evidence)
                {
                    push_dropped_warning(section.role, warnings);
                    results.insert(key, None);
                    continue;
                }
                if !verifier.is_active() {
                    let verified = match section.role {
                        SectionRole::Decision => {
                            verify_decision(item, eval, utterances, stems, known)
                        }
                        SectionRole::Task => {
                            verify_task(item, eval, utterances, stems, known, preset)
                        }
                        _ => None,
                    };
                    emit_outcome_warnings(section.role, item, &verified, warnings);
                    results.insert(key, verified);
                    continue;
                }
                if section.role == SectionRole::Decision {
                    VerifyKind::Decision
                } else {
                    VerifyKind::Task
                }
            } else if verifier.is_active()
                && !utterances.is_empty()
                && (!eval.neural_applied
                    || eval.max_prob >= NEURAL_PLAIN_MIN_PROB
                    || eval.has_lexical_evidence)
                && (is_question_sec
                    || plain_needs_verification(
                        item,
                        eval,
                        utterances,
                        known,
                        preset.protocol_mode == ProtocolMode::Strict || has_action_sections,
                    ))
            {
                if is_question_sec {
                    VerifyKind::Question
                } else {
                    VerifyKind::AttributedClaim
                }
            } else {
                continue;
            };

            let window = dialogue_window(eval, item, utterances);
            if window.is_empty() {
                if needs_support(section.role) {
                    push_dropped_warning(section.role, warnings);
                }
                results.insert(key, None);
                continue;
            }
            let window_text = joined_text(&window, utterances);
            let window_speakers = joined_speakers(&window, utterances);
            // Числа действий и вопросов сверяются жёстко; в обзорных пунктах расхождение понижает
            // доверие в ground.
            if !numbers_supported_with_speakers(&item.text, &window_text, &window_speakers) {
                if needs_support(section.role) || is_question_sec {
                    push_dropped_warning(section.role, warnings);
                    results.insert(key, None);
                }
                continue;
            }
            let norm_key = text::normalize(&item.text);
            if !seen_pending.insert((sec_idx, norm_key)) {
                results.insert(key, None);
                continue;
            }
            let item_stems = text::stem_set(&item.text);
            let item_nums = super::rules::numeric_tokens(&item.text);
            let sec_seen = seen_stems.entry(sec_idx).or_default();
            let near_dup = !item_stems.is_empty()
                && sec_seen.iter().any(|(prev_stems, prev_nums)| {
                    *prev_nums == item_nums && {
                        let union = item_stems.union(prev_stems).count();
                        union > 0 && item_stems.intersection(prev_stems).count() * 5 >= union * 4
                    }
                });
            if near_dup {
                results.insert(key, None);
                continue;
            }
            sec_seen.push((item_stems, item_nums));
            pending.push(PendingReview {
                key,
                kind,
                item,
                eval,
                window,
            });
        }
    }

    if !pending.is_empty() && verifier.is_active() {
        // Виды не смешиваются: правило MODE для вопросов модель переносила на факты того же пакета.
        pending.sort_by_key(|p| (p.kind, p.window.first().copied().unwrap_or(0)));
        let mut jobs: Vec<(&[PendingReview<'_>], Vec<VerifyCandidate>)> = Vec::new();
        for group in pending.chunk_by(|a, b| a.kind == b.kind) {
            let batch_size = if matches!(
                group[0].kind,
                VerifyKind::Question | VerifyKind::AttributedClaim
            ) {
                5
            } else {
                MAX_VERIFY_BATCH
            };
            for chunk in group.chunks(batch_size) {
                let batch: Vec<VerifyCandidate> = chunk
                    .iter()
                    .enumerate()
                    .map(|(id, p)| {
                        let (who, due) = p.item.task.as_ref().map(fields).unwrap_or_default();
                        VerifyCandidate {
                            id,
                            kind: p.kind,
                            text: p.item.text.clone(),
                            model_assignee: who.map(str::to_owned),
                            model_deadline: due.map(str::to_owned),
                            window_turns: p.window.clone(),
                        }
                    })
                    .collect();
                jobs.push((chunk, batch));
            }
        }
        let batch_refs: Vec<&[VerifyCandidate]> =
            jobs.iter().map(|(_, batch)| batch.as_slice()).collect();
        let initial =
            verifier.verify_claims_batches(&batch_refs, ctx.transcript, preset, ctx.language);

        for ((chunk, batch), first_result) in jobs.into_iter().zip(initial) {
            let by_id = resolve_batch_verdicts(verifier, &batch, first_result, ctx, preset);

            for (id, p) in chunk.iter().enumerate() {
                let outcome = match by_id.get(&id) {
                    Some(verdict) => audit_verdict(p.item, p.kind, p.eval, &p.window, verdict, ctx),
                    // Сбой или пропуск в ответе верификатора откатывается к эвристике, но с Low.
                    None => match p.kind {
                        VerifyKind::Decision => {
                            verify_decision(p.item, p.eval, utterances, stems, known)
                                .map(|it| mark_missing_verifier(it, ctx.language))
                        }
                        VerifyKind::Task => {
                            verify_task(p.item, p.eval, utterances, stems, known, ctx.preset)
                                .map(|it| mark_missing_verifier(it, ctx.language))
                        }
                        VerifyKind::Question | VerifyKind::AttributedClaim => {
                            Some(mark_missing_verifier(
                                SummaryItem {
                                    text: p.item.text.clone(),
                                    role: p.item.role,
                                    task: None,
                                    source_turns: cap_source_turns(p.eval.source_turns.clone()),
                                    confidence: None,
                                    confidence_note: None,
                                },
                                ctx.language,
                            ))
                        }
                    },
                };
                if needs_support(p.item.role) {
                    emit_outcome_warnings(p.item.role, p.item, &outcome, warnings);
                }
                results.insert(p.key, outcome);
            }
        }
    }

    results
}

fn has_negation_or_exception(norm: &str) -> bool {
    const MARKERS: &[&str] = &[
        "не",
        "нет",
        "ни",
        "без",
        "кроме",
        "за исключением",
        "однако",
        "но",
        "если",
        "только",
        "при условии",
        "not",
        "no",
        "without",
        "except",
        "unless",
        "however",
        "never",
    ];
    MARKERS
        .iter()
        .any(|m| text::contains_phrase_normalized(norm, m))
        || ["отказ", "отмен"]
            .iter()
            .any(|m| text::contains_prefix_phrase_normalized(norm, m))
}

fn plain_needs_verification(
    item: &ParsedItem,
    eval: &ItemEval,
    utterances: &[Utterance],
    known: &[String],
    strict_or_action_preset: bool,
) -> bool {
    if (eval.neural_applied && eval.max_prob < 0.30)
        || item.text.chars().any(|c| c.is_ascii_digit())
    {
        return true;
    }
    let norm = text::normalize(&item.text);
    if has_negation_or_exception(&norm)
        || [
            "потому",
            "так как",
            "из за",
            "поскольку",
            "поэтому",
            "чтобы",
            "истец",
            "ответчик",
            "суд",
            "считает",
            "заявляет",
            "утверждает",
            "возражает",
            "предложил",
            "попросил",
            "я",
            "plaintiff",
            "defendant",
            "applicant",
            "court",
            "because",
            "due to",
            "since",
            "therefore",
        ]
        .iter()
        .any(|m| text::contains_phrase_normalized(&norm, m))
        || [
            "причин",
            "вследств",
            "истц",
            "истиц",
            "ответчиц",
            "ответчик",
            "заявител",
            "судь",
            "судебн",
        ]
        .iter()
        .any(|m| text::contains_prefix_phrase_normalized(&norm, m))
    {
        return true;
    }
    let source_stems: HashSet<String> = eval
        .source_turns
        .iter()
        .filter_map(|&i| utterances.get(i))
        .flat_map(|u| text::stem_set(&u.text))
        .collect();
    let cited_speakers: Vec<&str> = eval
        .source_turns
        .iter()
        .chain(item.evidence.iter())
        .filter_map(|&i| utterances.get(i))
        .map(|u| u.speaker.as_str())
        .filter(|s| !extract::is_placeholder_name(s) && text::normalize(s) != "я")
        .collect();
    let neighbor_rebuttal = eval
        .source_turns
        .iter()
        .chain(item.evidence.iter())
        .any(|&i| {
            let spk = utterances
                .get(i)
                .map(|u| u.speaker.as_str())
                .unwrap_or_default();
            ((i + 1)..=(i + 4))
                .filter_map(|n| utterances.get(n).map(|nu| (n, nu)))
                .any(|(n, nu)| {
                    (nu.speaker != spk || extract::is_placeholder_name(spk))
                        && (has_negation_or_exception(&text::normalize(&nu.text))
                            || super::rules::reversal_signal(&nu.text))
                        && (!source_stems.is_disjoint(&text::stem_set(&nu.text))
                            || (n == i + 1 && nu.text.split_whitespace().count() <= 4))
                })
        });
    if neighbor_rebuttal {
        return true;
    }
    // В описательных пресетах без секций действий (лекции, заметки) уверенная опора реранкера
    // закрывает тезисы без цифр, отрицаний и возражений без отдельного прогона LLM.
    if !strict_or_action_preset && eval.neural_applied && eval.max_prob >= 0.45 {
        return false;
    }
    let has_source_negation = eval
        .source_turns
        .iter()
        .chain(item.evidence.iter())
        .filter_map(|&i| utterances.get(i))
        .any(|u| has_negation_or_exception(&text::normalize(&u.text)));
    if has_source_negation {
        return true;
    }
    let mut novel_stem = false;
    let mut novel_noun = false;
    let mut grounded_stems = 0usize;
    for word in item.text.split_whitespace() {
        let clean = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
        if clean.is_empty() {
            continue;
        }
        let wnorm = text::normalize(clean);
        if extract::is_singular_addressed_party(&wnorm)
            || known.iter().any(|k| extract::person_matches(clean, k))
            || cited_speakers
                .iter()
                .any(|s| extract::person_matches(clean, s))
            || super::rules::russian_ordinal_ge2(&wnorm).is_some()
        {
            return true;
        }
        let check_novel = clean.chars().count() >= 5
            || clean.contains('-')
            || clean.chars().any(|c| c.is_ascii_alphabetic());
        if check_novel && !source_stems.is_empty() {
            for part in clean.split('-') {
                let pnorm = text::normalize(part);
                if pnorm.chars().count() < 2 || text::is_stopword(&pnorm) {
                    continue;
                }
                let pstem = text::stem_token(&pnorm);
                if source_stems.contains(&pstem) {
                    grounded_stems += 1;
                } else {
                    novel_stem = true;
                    let is_verb_like = cues::action_verb(&pnorm)
                        || pnorm.ends_with("ли")
                        || pnorm.ends_with("ла")
                        || pnorm.ends_with("ло")
                        || pnorm.ends_with("ть")
                        || pnorm.ends_with("ться")
                        || pnorm.ends_with("но");
                    if !is_verb_like {
                        novel_noun = true;
                    }
                }
            }
        }
    }
    if eval.neural_applied && eval.max_prob >= 0.45 && grounded_stems >= 2 && !novel_noun {
        return false;
    }
    novel_stem
}

fn cap_source_turns(mut turns: Vec<usize>) -> Vec<usize> {
    turns.sort_unstable();
    turns.dedup();
    turns.truncate(MAX_SOURCE_TURNS);
    turns
}

fn mark_missing_verifier(mut item: SummaryItem, language: Language) -> SummaryItem {
    item.source_turns = cap_source_turns(item.source_turns);
    item.confidence = Some(ItemConfidence::Low);
    item.confidence_note = Some(match language {
        Language::En => "verifier response missing — check cited turns".to_owned(),
        _ => "ответ сверки пропущен — проверьте опорные реплики".to_owned(),
    });
    item
}

/// Защищает сопоставление вердиктов от сдвига `id` и `assignee` при неполном,
/// дублированном или сбойном ответе батча: при сбое батча > 1 перепроверяет по одному.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn collect_batch_verdicts(
    verifier: &mut dyn ClaimVerifier,
    batch: &[VerifyCandidate],
    ctx: &CheckCtx<'_>,
    preset: &Preset,
) -> HashMap<usize, super::verify::VerifyVerdict> {
    let first = verifier.verify_claims(batch, ctx.transcript, preset, ctx.language);
    resolve_batch_verdicts(verifier, batch, first, ctx, preset)
}

fn resolve_batch_verdicts(
    verifier: &mut dyn ClaimVerifier,
    batch: &[VerifyCandidate],
    first: Result<Vec<super::verify::VerifyVerdict>, String>,
    ctx: &CheckCtx<'_>,
    preset: &Preset,
) -> HashMap<usize, super::verify::VerifyVerdict> {
    let mut by_id = HashMap::new();
    match first {
        Ok(rows) => {
            let mut has_conflict = rows.len() != batch.len();
            for row in &rows {
                if row.id >= batch.len() || by_id.contains_key(&row.id) {
                    has_conflict = true;
                    break;
                }
                by_id.insert(row.id, row.clone());
            }
            if !has_conflict || batch.len() <= 1 {
                return by_id;
            }
        }
        Err(_) if batch.len() <= 1 => return by_id,
        Err(_) => {}
    }

    // При сдвиге, пропуске или ошибке батча запрашиваем по одному кандидату с id=0,
    // чтобы сбой или ответ одного пункта не ломал остальные.
    let mut isolated = HashMap::new();
    for (idx, cand) in batch.iter().enumerate() {
        let mut single = cand.clone();
        single.id = 0;
        if let Ok(rows) = verifier.verify_claims(&[single], ctx.transcript, preset, ctx.language) {
            if let Some(row) = rows.into_iter().find(|r| r.id == 0) {
                isolated.insert(idx, row);
            }
        }
    }
    isolated
}

fn emit_outcome_warnings(
    role: SectionRole,
    item: &ParsedItem,
    verified: &Option<SummaryItem>,
    warnings: &mut Vec<Warning>,
) {
    match (role, verified) {
        (SectionRole::Decision, None) => push_once(warnings, Warning::DecisionWithoutCue),
        (SectionRole::Task, None) => push_once(warnings, Warning::ItemsDroppedUnsupported),
        (SectionRole::Task, Some(verified_item)) => {
            emit_task_warnings(item, verified_item, warnings);
        }
        _ => {}
    }
}

fn push_dropped_warning(role: SectionRole, warnings: &mut Vec<Warning>) {
    match role {
        SectionRole::Decision => push_once(warnings, Warning::DecisionWithoutCue),
        SectionRole::Task => push_once(warnings, Warning::ItemsDroppedUnsupported),
        _ => {}
    }
}

fn emit_task_warnings(asked: &ParsedItem, verified: &SummaryItem, warnings: &mut Vec<Warning>) {
    let (who, due) = verified.task.as_ref().map(fields).unwrap_or_default();
    let (asked_who, asked_due) = asked.task.as_ref().map(fields).unwrap_or_default();
    if asked_who.is_some() && who.is_none() {
        push_once(warnings, Warning::AssigneeNotStated);
    }
    let asked_norm = asked_due
        .filter(|d| !d.trim().is_empty() && !deadline::is_absent_deadline(d))
        .map(text::normalize);
    let due_norm = due.map(text::normalize);
    if asked_norm != due_norm {
        push_once(
            warnings,
            if due.is_some() {
                Warning::DeadlineRecovered
            } else {
                Warning::DeadlineNotStated
            },
        );
    }
}

fn fields(task: &TaskMeta) -> (Option<&str>, Option<&str>) {
    (task.assignee.as_deref(), task.deadline.as_deref())
}

fn verify_decision(
    item: &ParsedItem,
    eval: &ItemEval,
    utterances: &[Utterance],
    stems: &[HashSet<String>],
    known: &[String],
) -> Option<SummaryItem> {
    if utterances.is_empty() || eval.candidates.is_empty() {
        return None;
    }
    let topic = decision_topic(&item.text);
    let ordered = prioritized_turns(eval, &topic, stems);

    for &turn_idx in &ordered {
        let source = &utterances[turn_idx].text;
        let cited = cited_turns(&[turn_idx], &item.evidence, utterances);
        let cited_text = joined_text(&cited, utterances);
        let cited_norm = text::normalize(&cited_text);
        let cited_speakers = joined_speakers(&cited, utterances);
        if !numbers_supported_with_speakers(&item.text, &cited_text, &cited_speakers)
            || !hard_facts_supported_with_speakers(
                &item.text,
                known,
                &cited_text,
                &cited_norm,
                &cited_speakers,
            )
        {
            continue;
        }
        if verbatim_decision(&item.text, source)
            && !super::rules::reversal_signal(source)
            && !cancelled_after(turn_idx, &eval.context, &topic, &item.text, utterances)
        {
            let source_turns = merge_source_turns(&[turn_idx], &eval.source_turns, utterances);
            return Some(SummaryItem {
                text: item.text.clone(),
                role: item.role,
                task: None,
                source_turns,
                confidence: Some(ItemConfidence::High),
                confidence_note: None,
            });
        }
    }

    let citations: Vec<usize> = item
        .evidence
        .iter()
        .copied()
        .filter(|&i| i < utterances.len() && !utterances[i].text.trim().is_empty())
        .collect();
    let mut ref_windows: Vec<Vec<usize>> = Vec::new();
    if !citations.is_empty() {
        ref_windows.push(citations.clone());
    }
    for &turn_idx in &ordered {
        if let Some(prev) = turn_idx.checked_sub(1) {
            if !utterances[prev].text.trim().is_empty() {
                ref_windows.push(vec![prev, turn_idx]);
            }
        }
        ref_windows.push(vec![turn_idx]);
    }

    for refs in ref_windows {
        let combined = joined_text(&refs, utterances);
        let cited = cited_turns(&refs, &item.evidence, utterances);
        let cited_text = joined_text(&cited, utterances);
        let cited_norm = text::normalize(&cited_text);
        let cited_speakers = joined_speakers(&cited, utterances);
        if !numbers_supported_with_speakers(&item.text, &cited_text, &cited_speakers)
            || !hard_facts_supported_with_speakers(
                &item.text,
                known,
                &cited_text,
                &cited_norm,
                &cited_speakers,
            )
            || topic.is_disjoint(&text::stem_set(&combined))
        {
            continue;
        }
        if confirmed_decision(&eval.context, &refs, &topic, utterances) {
            let source_turns = merge_source_turns(&refs, &eval.source_turns, utterances);
            return Some(SummaryItem {
                text: item.text.clone(),
                role: item.role,
                task: None,
                source_turns,
                confidence: Some(ItemConfidence::High),
                confidence_note: None,
            });
        }
    }

    None
}

fn cited_turns(primary: &[usize], extra: &[usize], utterances: &[Utterance]) -> Vec<usize> {
    let mut out = Vec::with_capacity(primary.len() + extra.len());
    for &idx in primary.iter().chain(extra.iter()) {
        if idx < utterances.len() && !utterances[idx].text.trim().is_empty() && !out.contains(&idx)
        {
            out.push(idx);
        }
    }
    out
}

fn joined_text(indices: &[usize], utterances: &[Utterance]) -> String {
    indices
        .iter()
        .map(|&idx| utterances[idx].text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn joined_speakers<'a>(indices: &[usize], utterances: &'a [Utterance]) -> Vec<&'a str> {
    indices
        .iter()
        .map(|&idx| utterances[idx].speaker.as_str())
        .collect()
}

pub(super) fn cancelled_after(
    turn_idx: usize,
    context: &std::collections::BTreeSet<usize>,
    topic: &HashSet<String>,
    decision_text: &str,
    utterances: &[Utterance],
) -> bool {
    let norm_dec = text::normalize(decision_text);
    let negative_rule = [
        "не",
        "запрет",
        "исключить",
        "отказаться",
        "without",
        "not",
        "no",
    ]
    .iter()
    .any(|m| text::contains_phrase_normalized(&norm_dec, m));
    let relates = |t: &str| !topic.is_disjoint(&text::stem_set(t));
    context.range(turn_idx + 1..).any(|&later| {
        let update = &utterances[later].text;
        let rejected = if negative_rule {
            crate::cues::decision_cancelled_hard(update)
        } else {
            super::rules::decision_rejected(update)
        };
        (rejected || super::rules::status_quo_revert(update))
            && (relates(update)
                || (later == turn_idx + 1
                    && matches!(
                        text::normalize(update).as_str(),
                        "отменяем" | "нет отменяем" | "cancelled" | "canceled"
                    )
                    || (!negative_rule
                        && later == turn_idx + 1
                        && matches!(
                            text::normalize(update).as_str(),
                            "не принимаем" | "не будем"
                        ))))
    })
}

fn verify_task(
    item: &ParsedItem,
    eval: &ItemEval,
    utterances: &[Utterance],
    stems: &[HashSet<String>],
    known: &[String],
    preset: &Preset,
) -> Option<SummaryItem> {
    if utterances.is_empty() || eval.candidates.is_empty() || cues::task_rejected(&item.text) {
        return None;
    }
    let collapsed = crate::prompt::is_diarization_collapsed(utterances, preset);
    let item_stems = text::stem_set(&item.text);
    let ordered = prioritized_turns(eval, &item_stems, stems);

    for turn_idx in ordered {
        if item_stems.is_disjoint(&stems[turn_idx]) {
            continue;
        }
        if let Some(verified) = direct_task(item, turn_idx, utterances, known, collapsed) {
            let source_turns = merge_source_turns(&[turn_idx], &eval.source_turns, utterances);
            return Some(SummaryItem {
                source_turns,
                ..verified
            });
        }
    }
    None
}

fn prioritized_turns(
    eval: &ItemEval,
    topic: &HashSet<String>,
    stems: &[HashSet<String>],
) -> Vec<usize> {
    let mut turns = eval.candidates.clone();
    turns.sort_unstable_by(|&a, &b| {
        let prob_a = eval.turn_probs.get(&a).copied().unwrap_or(0.0);
        let prob_b = eval.turn_probs.get(&b).copied().unwrap_or(0.0);
        let ov_a = topic.intersection(&stems[a]).count();
        let ov_b = topic.intersection(&stems[b]).count();
        prob_b
            .total_cmp(&prob_a)
            .then_with(|| ov_b.cmp(&ov_a))
            .then_with(|| a.cmp(&b))
    });
    turns
}

fn direct_task(
    item: &ParsedItem,
    turn_idx: usize,
    utterances: &[Utterance],
    known: &[String],
    collapsed: bool,
) -> Option<SummaryItem> {
    let turn = &utterances[turn_idx];
    let source = &turn.text;
    let normalized = text::normalize(source);
    let item_stems = text::stem_set(&item.text);
    let common = item_stems.intersection(&text::stem_set(source)).count();
    let cited = cited_turns(&[turn_idx], &item.evidence, utterances);
    let cited_text = joined_text(&cited, utterances);
    let cited_norm = text::normalize(&cited_text);
    let cited_speakers = joined_speakers(&cited, utterances);
    if common == 0
        || !numbers_supported_with_speakers(&item.text, &cited_text, &cited_speakers)
        || !hard_facts_supported_with_speakers(
            &item.text,
            known,
            &cited_text,
            &cited_norm,
            &cited_speakers,
        )
        || cues::task_rejected(&item.text)
    {
        return None;
    }

    let kind = sentence_task_kind(source, &item_stems, known).or_else(|| {
        if cues::task_negated(source) || cues::question_line(source) {
            return None;
        }
        extract::task_kind(source, &normalized, known).or_else(|| {
            clause_task_kind(source, known).or_else(|| {
                cues::task_cue(source)
                    .then_some(TaskKind::Explicit)
                    .filter(|_| !cues::task_rejected(source) && extract::explicit_action(source))
            })
        })
    })?;

    let mut assignee = extract::assignee_for(
        source,
        None,
        if collapsed { None } else { Some(&turn.speaker) },
        known,
        kind,
    );
    if assignee.is_none() {
        for &ev_idx in cited.iter().skip(1) {
            let ev = &utterances[ev_idx];
            if cues::task_negated(&ev.text) {
                continue;
            }
            let ev_norm = text::normalize(&ev.text);
            if let Some(ev_kind) = extract::task_kind(&ev.text, &ev_norm, known) {
                if let Some(who) = extract::assignee_for(
                    &ev.text,
                    Some(&ev.text),
                    if collapsed { None } else { Some(&ev.speaker) },
                    known,
                    ev_kind,
                ) {
                    assignee = Some(who);
                    break;
                }
            }
        }
    }
    if collapsed
        && assignee
            .as_deref()
            .is_some_and(|a| text::normalize(a) == "я")
    {
        assignee = None;
    }
    let local_due_turns: Vec<usize> = cited
        .iter()
        .copied()
        .filter(|&idx| idx.abs_diff(turn_idx) <= 2)
        .collect();
    let model_due = item.task.as_ref().and_then(|t| t.deadline.as_deref());
    let (due_out, _) = deadline::reconcile_in_window(
        &[model_due],
        &item.text,
        utterances,
        &local_due_turns,
        &cited,
    );
    Some(SummaryItem {
        text: item.text.clone(),
        role: item.role,
        task: Some(TaskMeta {
            assignee,
            deadline: due_out.deadline,
            deadline_source: due_out.source,
        }),
        source_turns: Vec::new(),
        confidence: Some(ItemConfidence::High),
        confidence_note: None,
    })
}

fn sentence_task_kind(
    source: &str,
    item_stems: &HashSet<String>,
    known: &[String],
) -> Option<TaskKind> {
    let sentences: Vec<&str> = source
        .split_inclusive(['.', '!', '?'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if sentences.len() <= 1 {
        return None;
    }
    for sent in sentences {
        if cues::task_negated(sent) || cues::question_line(sent) {
            continue;
        }
        if item_stems.is_disjoint(&text::stem_set(sent)) {
            continue;
        }
        let norm = text::normalize(sent);
        if let Some(kind) = extract::task_kind(sent, &norm, known)
            .or_else(|| clause_task_kind(sent, known))
            .or_else(|| {
                cues::task_cue(sent)
                    .then_some(TaskKind::Explicit)
                    .filter(|_| !cues::task_rejected(sent) && extract::explicit_action(sent))
            })
        {
            return Some(kind);
        }
    }
    None
}

fn clause_task_kind(source: &str, known: &[String]) -> Option<TaskKind> {
    source
        .split(['.', '!', '?', ';', ','])
        .map(str::trim)
        .filter(|clause| !clause.is_empty() && !cues::task_rejected(clause))
        .find_map(|clause| {
            let clause_norm = text::normalize(clause);
            extract::task_kind(clause, &clause_norm, known).or_else(|| {
                (cues::task_cue(clause) && extract::explicit_action(clause))
                    .then_some(TaskKind::Explicit)
            })
        })
}

fn merge_source_turns(
    confirmed: &[usize],
    suggested: &[usize],
    utterances: &[Utterance],
) -> Vec<usize> {
    let mut out = Vec::with_capacity(MAX_SOURCE_TURNS);
    for &idx in confirmed.iter().chain(suggested.iter()) {
        if out.len() >= MAX_SOURCE_TURNS {
            break;
        }
        if idx < utterances.len() && !utterances[idx].text.trim().is_empty() && !out.contains(&idx)
        {
            out.push(idx);
        }
    }
    out.sort_unstable();
    out.dedup();
    out.truncate(MAX_SOURCE_TURNS);
    out
}
