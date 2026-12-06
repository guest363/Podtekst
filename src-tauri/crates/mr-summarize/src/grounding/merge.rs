use std::collections::HashSet;

use super::rerank::calibrate_logit;
use super::{PairScorer, Scored};
use crate::artifact::SummaryItem;
use crate::parse::ParsedSection;
use crate::preset::{Detail, Preset, SectionRole};
use crate::text::{self, Transcript};

const NEURAL_DEDUPE_MIN_PROB: f32 = 0.72;

pub(super) fn merge_fallback(
    sections: &mut [Vec<Scored>],
    specs: &[ParsedSection],
    transcript: &Transcript,
    preset: &Preset,
) -> usize {
    let mut added = 0usize;
    for candidate in crate::extract::candidates(transcript, preset) {
        let Some(index) = specs.iter().position(|s| s.id == candidate.section_id) else {
            continue;
        };
        if let Some(position) = sections[index]
            .iter()
            .position(|existing| same_task_or_evidence(&existing.item, &candidate.item))
        {
            if metadata_score(&candidate.item) > metadata_score(&sections[index][position].item) {
                sections[index][position] = Scored {
                    item: candidate.item,
                    ev: 1.0,
                };
                added += 1;
            }
            continue;
        }
        sections[index].push(Scored {
            item: candidate.item,
            ev: 1.0,
        });
        added += 1;
    }
    added
}

fn same_task_or_evidence(model: &SummaryItem, fallback: &SummaryItem) -> bool {
    let a = text::stem_set(&model.text);
    let b = text::stem_set(&fallback.text);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let intersection = a.intersection(&b).count();
    let union = a.union(&b).count();
    let jaccard = intersection as f64 / union.max(1) as f64;
    let containment = intersection as f64 / a.len().min(b.len()).max(1) as f64;
    let task_like = model.task.is_some() || fallback.task.is_some();
    if task_like {
        let model_key = crate::extract::task_object_key(&model.text);
        let fallback_key = crate::extract::task_object_key(&fallback.text);
        if model_key.is_some() && model_key == fallback_key {
            return true;
        }
    }
    if task_like {
        intersection >= 2 && (jaccard >= 0.3 || containment >= 0.5)
    } else {
        jaccard >= 0.6 || containment >= 0.8
    }
}

fn metadata_score(item: &SummaryItem) -> u8 {
    let Some(task) = item.task.as_ref() else {
        return 0;
    };
    u8::from(task.assignee.is_some()) + u8::from(task.deadline.is_some())
}

fn shares_source_turn(a: &SummaryItem, b: &SummaryItem) -> bool {
    !a.source_turns.is_empty() && a.source_turns.iter().any(|t| b.source_turns.contains(t))
}

fn better_scored(candidate: &Scored, existing: &Scored) -> bool {
    candidate
        .ev
        .total_cmp(&existing.ev)
        .then_with(|| metadata_score(&candidate.item).cmp(&metadata_score(&existing.item)))
        .is_gt()
}

pub(super) fn dedupe(items: &mut Vec<Scored>, role: SectionRole, lexical_shared: bool) {
    let mut kept: Vec<Scored> = Vec::new();
    let mut kept_tokens: Vec<HashSet<String>> = Vec::new();
    let mut kept_nums: Vec<HashSet<String>> = Vec::new();
    for candidate in items.drain(..) {
        let tokens = text::stem_set(&candidate.item.text);
        let cand_nums = super::rules::numeric_tokens(&candidate.item.text);
        let duplicate = kept.iter_mut().enumerate().find(|(index, existing)| {
            let shared_turn = shares_source_turn(&candidate.item, &existing.item);
            let ex_nums = &kept_nums[*index];
            if !shared_turn {
                // Пункты из разных реплик с разными явными числами (этап 1 vs 2) — не дубли.
                if !cand_nums.is_empty() && !ex_nums.is_empty() && cand_nums != *ex_nums {
                    return false;
                }
            }
            let other = &kept_tokens[*index];
            let j = jaccard(&tokens, other);
            if j >= 0.8 {
                return true;
            }
            let inter = tokens.intersection(other).count();
            let containment = inter as f64 / tokens.len().min(other.len()).max(1) as f64;
            if !lexical_shared || !shared_turn || tokens.is_empty() || other.is_empty() {
                return false;
            }
            if role == SectionRole::Status {
                inter >= 3 && (containment >= 0.60 || j >= 0.45)
            } else {
                inter >= 4 && containment >= 0.60
            }
        });
        match duplicate {
            Some((index, existing)) if better_scored(&candidate, existing) => {
                *existing = candidate;
                kept_tokens[index] = tokens;
                kept_nums[index] = cand_nums;
            }
            Some(_) => {}
            None => {
                kept.push(candidate);
                kept_tokens.push(tokens);
                kept_nums.push(cand_nums);
            }
        }
    }
    *items = kept;
}

pub(super) fn dedupe_status_sections(
    sections: &mut [Vec<Scored>],
    specs: &[ParsedSection],
    lexical_shared: bool,
) {
    if !lexical_shared {
        return;
    }
    let priority = status_priority(specs);
    if priority.len() < 2 {
        return;
    }
    let mut seen: Vec<(Vec<usize>, HashSet<String>)> = Vec::new();
    for sec_idx in priority {
        let mut kept = Vec::with_capacity(sections[sec_idx].len());
        for scored in sections[sec_idx].drain(..) {
            let stems = text::stem_set(&scored.item.text);
            let turns = &scored.item.source_turns;
            let duplicate = seen.iter().any(|(prev_turns, prev_stems)| {
                let shares = !turns.is_empty() && turns.iter().any(|t| prev_turns.contains(t));
                if !shares || stems.is_empty() || prev_stems.is_empty() {
                    return false;
                }
                let inter = stems.intersection(prev_stems).count();
                let jac = inter as f64 / stems.union(prev_stems).count().max(1) as f64;
                let cont = inter as f64 / stems.len().min(prev_stems.len()).max(1) as f64;
                inter >= 3 && (cont >= 0.60 || jac >= 0.45)
            });
            if !duplicate {
                seen.push((turns.clone(), stems));
                kept.push(scored);
            }
        }
        sections[sec_idx] = kept;
    }
}

fn same_numbers(a: &str, b: &str) -> bool {
    super::rules::numeric_tokens(a) == super::rules::numeric_tokens(b)
}

/// Семантическая дедупликация пар с общей опорной репликой через уже загруженный
/// реранкер: отличает перефраз одной мысли от двух разных фактов из длинной реплики.
pub(super) fn dedupe_neural(
    sections: &mut [Vec<Scored>],
    specs: &[ParsedSection],
    scorer: &mut dyn PairScorer,
) {
    if !scorer.is_neural() {
        return;
    }
    let all_stems: Vec<Vec<HashSet<String>>> = sections
        .iter()
        .map(|g| g.iter().map(|s| text::stem_set(&s.item.text)).collect())
        .collect();
    let all_nums: Vec<Vec<HashSet<String>>> = sections
        .iter()
        .map(|g| {
            g.iter()
                .map(|s| super::rules::numeric_tokens(&s.item.text))
                .collect()
        })
        .collect();
    let mut pair_indices: Vec<(usize, usize, usize, usize)> = Vec::new();
    for (sec_idx, group) in sections.iter().enumerate() {
        for i in 0..group.len() {
            for j in (i + 1)..group.len() {
                if shares_source_turn(&group[i].item, &group[j].item)
                    && all_nums[sec_idx][i] == all_nums[sec_idx][j]
                    && jaccard(&all_stems[sec_idx][i], &all_stems[sec_idx][j]) >= 0.18
                {
                    pair_indices.push((sec_idx, i, sec_idx, j));
                }
            }
        }
    }
    let priority = status_priority(specs);
    for (pa, &sa) in priority.iter().enumerate() {
        for &sb in &priority[pa + 1..] {
            for i in 0..sections[sa].len() {
                for j in 0..sections[sb].len() {
                    if shares_source_turn(&sections[sa][i].item, &sections[sb][j].item)
                        && all_nums[sa][i] == all_nums[sb][j]
                        && jaccard(&all_stems[sa][i], &all_stems[sb][j]) >= 0.18
                    {
                        pair_indices.push((sa, i, sb, j));
                    }
                }
            }
        }
    }
    if pair_indices.is_empty() {
        return;
    }
    let pairs: Vec<(&str, &str)> = pair_indices
        .iter()
        .map(|&(sa, ia, sb, ib)| {
            (
                sections[sa][ia].item.text.as_str(),
                sections[sb][ib].item.text.as_str(),
            )
        })
        .collect();
    let Ok(logits) = scorer.score_pairs(&pairs) else {
        return;
    };
    if logits.len() != pair_indices.len() {
        return;
    }
    let mut drop_set: HashSet<(usize, usize)> = HashSet::new();
    for (&(sa, ia, sb, ib), logit) in pair_indices.iter().zip(logits) {
        if calibrate_logit(logit) < NEURAL_DEDUPE_MIN_PROB {
            continue;
        }
        if drop_set.contains(&(sa, ia)) || drop_set.contains(&(sb, ib)) {
            continue;
        }
        if sa != sb {
            drop_set.insert((sb, ib));
        } else if better_scored(&sections[sb][ib], &sections[sa][ia]) {
            drop_set.insert((sa, ia));
        } else {
            drop_set.insert((sb, ib));
        }
    }
    if drop_set.is_empty() {
        return;
    }
    retain_not_in(sections, &drop_set);
}

fn retain_not_in(sections: &mut [Vec<Scored>], drop_set: &HashSet<(usize, usize)>) {
    for (sec_idx, group) in sections.iter_mut().enumerate() {
        let mut idx = 0usize;
        group.retain(|_| {
            let keep = !drop_set.contains(&(sec_idx, idx));
            idx += 1;
            keep
        });
    }
}

fn is_group_rule_or_scheduled_date(raw: &str) -> bool {
    let norm = text::normalize(raw);
    let has_phrase = [
        "по понедельникам",
        "по вторникам",
        "по средам",
        "по четвергам",
        "по пятницам",
        "по субботам",
        "по воскресеньям",
        "всем сотрудникам",
        "всем участникам",
        "для всех",
        "каждый спринт",
        "порядок работы",
        "every week",
        "all members",
    ]
    .iter()
    .any(|m| text::contains_phrase_normalized(&norm, m));
    let words: Vec<&str> = norm.split_whitespace().collect();
    let has_rule_stem = words.iter().any(|w| {
        w.starts_with("правил")
            || w.starts_with("запрет")
            || w.starts_with("запрещ")
            || w.starts_with("еженедел")
            || *w == "policy"
    });
    if has_phrase || has_rule_stem {
        return true;
    }
    let has_event = words.iter().any(|w| {
        w.starts_with("заседан")
            || w.starts_with("слушан")
            || w.starts_with("встреч")
            || w.starts_with("созвон")
            || matches!(*w, "hearing" | "hearings" | "meeting" | "meetings")
    });
    let has_schedule = words.iter().any(|w| {
        w.starts_with("назнач")
            || w.starts_with("состои")
            || w.starts_with("перенес")
            || *w == "scheduled"
    }) || text::contains_phrase_normalized(&norm, "на следующую");
    has_event && has_schedule
}

fn has_concrete_task_action(item: &SummaryItem) -> bool {
    if item.task.as_ref().is_some_and(|t| t.assignee.is_some()) {
        return true;
    }
    item.text.split_whitespace().any(|w| {
        let clean = w.trim_matches(|c: char| !c.is_alphanumeric());
        let norm = text::normalize(clean);
        crate::cues::action_verb(w)
            || norm.ends_with("ть")
            || norm.ends_with("ться")
            || norm.ends_with("ти")
            || norm.ends_with("чь")
    })
}

fn strip_condition_suffix(raw: &str) -> &str {
    let trimmed = raw.trim();
    for tag in [" (условие: ", " (condition: "] {
        if let Some(pos) = trimmed.rfind(tag) {
            if trimmed[pos + tag.len()..].ends_with(')') {
                return trimmed[..pos].trim_end();
            }
        }
    }
    trimmed
}

fn is_protected_decision_choice(raw: &str) -> bool {
    if is_group_rule_or_scheduled_date(raw) {
        return true;
    }
    let norm = text::normalize(raw);
    norm.split_whitespace().any(|w| {
        w.starts_with("оцен")
            || w.starts_with("бюджет")
            || w.starts_with("спринт")
            || w.starts_with("объем")
            || w.starts_with("лимит")
            || w.starts_with("договор")
            || w.starts_with("исключ")
            || w.starts_with("перенос")
            || w.starts_with("отказ")
            || w.starts_with("приоритизац")
    }) || [
        "в обмен",
        "чтобы освобод",
        "принимать задачи",
        "берет на себя",
    ]
    .iter()
    .any(|p| norm.contains(p))
}

fn merge_same_anchor_decisions(sections: &mut [Vec<Scored>], specs: &[ParsedSection]) {
    let is_dec =
        |spec: &ParsedSection| spec.role == SectionRole::Decision || spec.id == "decisions";
    for (sec_idx, spec) in specs.iter().enumerate() {
        if !is_dec(spec) || sections[sec_idx].len() < 2 {
            continue;
        }
        let group = &mut sections[sec_idx];
        let mut dropped = vec![false; group.len()];
        for i in 0..group.len() {
            if dropped[i] || group[i].item.source_turns.is_empty() {
                continue;
            }
            for j in (i + 1)..group.len() {
                if dropped[j] || group[j].item.source_turns.is_empty() {
                    continue;
                }
                let t_a = &group[i].item.source_turns;
                let t_b = &group[j].item.source_turns;
                let same_anchor = t_a == t_b
                    || (t_a.len() == 1 && t_b.last() == Some(&t_a[0]))
                    || (t_b.len() == 1 && t_a.last() == Some(&t_b[0]));
                if !same_anchor {
                    continue;
                }
                let n_a = super::rules::numeric_tokens(&group[i].item.text);
                let n_b = super::rules::numeric_tokens(&group[j].item.text);
                if !n_a.is_empty() && !n_b.is_empty() && n_a != n_b {
                    continue;
                }
                let s_a = text::stem_set(strip_condition_suffix(&group[i].item.text));
                let s_b = text::stem_set(strip_condition_suffix(&group[j].item.text));
                if !s_a.intersection(&s_b).any(|stem| stem.chars().count() >= 4) {
                    continue;
                }
                let b_is_primary = (t_b.len(), !n_b.is_empty(), group[j].item.text.len())
                    > (t_a.len(), !n_a.is_empty(), group[i].item.text.len());
                let (pri, sec) = if b_is_primary { (j, i) } else { (i, j) };
                let sec_raw = strip_condition_suffix(&group[sec].item.text)
                    .trim()
                    .trim_end_matches('.');
                let pri_text = group[pri].item.text.clone();
                if !sec_raw.is_empty() && !pri_text.to_lowercase().contains(&sec_raw.to_lowercase())
                {
                    let sec_stems = text::stem_set(sec_raw);
                    let pri_stems = text::stem_set(&pri_text);
                    let covered = !sec_stems.is_empty()
                        && sec_stems.intersection(&pri_stems).count() * 5 >= sec_stems.len() * 3;
                    if !covered {
                        if !sec_raw.contains('?')
                            && sec_raw.chars().count() <= 100
                            && sec_raw.split_whitespace().count() <= 15
                            && super::rules::has_explicit_condition_cue(sec_raw)
                            && !pri_text.contains("(условие:")
                        {
                            group[pri].item.text =
                                format!("{} (условие: {})", pri_text.trim_end(), sec_raw);
                        } else if sec_raw.chars().count() <= 100 {
                            group[pri].item.text =
                                format!("{}; {}", pri_text.trim_end_matches('.'), sec_raw);
                        }
                    }
                }
                dropped[sec] = true;
                if pri == j {
                    break;
                }
            }
        }
        let mut idx = 0usize;
        group.retain(|_| {
            let keep = !dropped[idx];
            idx += 1;
            keep
        });
    }
}

pub(super) fn dedupe_cross_section(sections: &mut [Vec<Scored>], specs: &[ParsedSection]) {
    merge_same_anchor_decisions(sections, specs);
    let stems: Vec<Vec<HashSet<String>>> = sections
        .iter()
        .map(|g| {
            g.iter()
                .map(|s| text::stem_set(strip_condition_suffix(&s.item.text)))
                .collect()
        })
        .collect();
    let is_q = |spec: &ParsedSection| matches!(spec.id.as_str(), "questions" | "open_topics");
    let is_brief = |spec: &ParsedSection| spec.role == SectionRole::Plain && !is_q(spec);
    let is_dec =
        |spec: &ParsedSection| spec.role == SectionRole::Decision || spec.id == "decisions";
    let is_task = |spec: &ParsedSection| {
        spec.role == SectionRole::Task
            || matches!(spec.id.as_str(), "tasks" | "next_steps" | "todo")
    };
    let matches_dup =
        |sa: usize, ia: usize, sb: usize, ib: usize, shared_min_j: f64, default_min_j: f64| {
            let a = &sections[sa][ia].item;
            let b = &sections[sb][ib].item;
            let min_j = if shares_source_turn(a, b) {
                shared_min_j
            } else {
                default_min_j
            };
            !stems[sa][ia].is_empty()
                && !stems[sb][ib].is_empty()
                && same_numbers(
                    strip_condition_suffix(&a.text),
                    strip_condition_suffix(&b.text),
                )
                && jaccard(&stems[sa][ia], &stems[sb][ib]) >= min_j
        };

    let mut drop_set: HashSet<(usize, usize)> = HashSet::new();
    let mut decisions_remaining: usize = specs
        .iter()
        .enumerate()
        .filter(|(_, s)| is_dec(s))
        .map(|(idx, _)| sections[idx].len())
        .sum();
    for (d_sec, d_spec) in specs.iter().enumerate().filter(|(_, s)| is_dec(s)) {
        for (t_sec, t_spec) in specs.iter().enumerate().filter(|(_, s)| is_task(s)) {
            if d_sec == t_sec && d_spec.id == t_spec.id {
                continue;
            }
            for di in 0..sections[d_sec].len() {
                if drop_set.contains(&(d_sec, di)) {
                    continue;
                }
                for ti in 0..sections[t_sec].len() {
                    if drop_set.contains(&(t_sec, ti)) {
                        continue;
                    }
                    let dec_item = &sections[d_sec][di].item;
                    let task_item = &sections[t_sec][ti].item;
                    let is_dup = matches_dup(d_sec, di, t_sec, ti, 0.62, 0.72)
                        || (shares_source_turn(dec_item, task_item)
                            && !stems[d_sec][di].is_empty()
                            && !stems[t_sec][ti].is_empty()
                            && same_numbers(
                                strip_condition_suffix(&dec_item.text),
                                strip_condition_suffix(&task_item.text),
                            )
                            && containment(&stems[d_sec][di], &stems[t_sec][ti]) >= 0.75);
                    if !is_dup {
                        continue;
                    }
                    let keep_task = decisions_remaining > 1
                        && !is_protected_decision_choice(&dec_item.text)
                        && !is_group_rule_or_scheduled_date(&task_item.text)
                        && has_concrete_task_action(task_item);
                    if keep_task {
                        drop_set.insert((d_sec, di));
                        decisions_remaining -= 1;
                        break;
                    } else {
                        drop_set.insert((t_sec, ti));
                    }
                }
            }
        }
    }

    let narrative_secs: Vec<usize> = specs
        .iter()
        .enumerate()
        .filter(|(_, s)| is_brief(s))
        .map(|(i, _)| i)
        .collect();
    // Дословный повтор между обзорными разделами (одна фраза в «Сторонах» и «Фактах») читается
    // как две мысли; остаётся копия в первом по шаблону разделе.
    for (pos, &first) in narrative_secs.iter().enumerate() {
        for &later in &narrative_secs[pos + 1..] {
            for fi in 0..sections[first].len() {
                if drop_set.contains(&(first, fi)) {
                    continue;
                }
                for li in 0..sections[later].len() {
                    if !drop_set.contains(&(later, li))
                        && matches_dup(first, fi, later, li, 0.8, 0.8)
                    {
                        drop_set.insert((later, li));
                    }
                }
            }
        }
    }

    let action_secs: Vec<usize> = specs
        .iter()
        .enumerate()
        .filter(|(_, s)| is_dec(s) || is_task(s))
        .map(|(i, _)| i)
        .collect();
    for (b_sec, _) in specs.iter().enumerate().filter(|(_, s)| is_brief(s)) {
        for bi in 0..sections[b_sec].len() {
            let dup = action_secs.iter().any(|&a_sec| {
                (0..sections[a_sec].len()).any(|ai| {
                    !drop_set.contains(&(a_sec, ai))
                        && matches_dup(b_sec, bi, a_sec, ai, 0.62, 0.68)
                })
            });
            if dup {
                drop_set.insert((b_sec, bi));
            }
        }
    }

    let primary_secs: Vec<usize> = specs
        .iter()
        .enumerate()
        .filter(|(_, s)| is_brief(s) || is_dec(s) || is_task(s))
        .map(|(i, _)| i)
        .collect();
    for (q_sec, _) in specs.iter().enumerate().filter(|(_, s)| is_q(s)) {
        for qi in 0..sections[q_sec].len() {
            let dup = primary_secs.iter().any(|&p_sec| {
                (0..sections[p_sec].len()).any(|pi| {
                    !drop_set.contains(&(p_sec, pi))
                        && matches_dup(q_sec, qi, p_sec, pi, 0.55, 0.68)
                })
            });
            if dup {
                drop_set.insert((q_sec, qi));
            }
        }
    }

    if !drop_set.is_empty() {
        retain_not_in(sections, &drop_set);
    }
}

fn status_priority(specs: &[ParsedSection]) -> Vec<usize> {
    let mut priority: Vec<usize> = ["blockers", "in_progress", "done"]
        .iter()
        .filter_map(|id| specs.iter().position(|s| s.id == *id))
        .collect();
    for (idx, spec) in specs.iter().enumerate() {
        if spec.role == SectionRole::Status && !priority.contains(&idx) {
            priority.push(idx);
        }
    }
    priority
}

fn containment(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    a.intersection(b).count() as f64 / a.len().min(b.len()) as f64
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let union = a.union(b).count();
    if union == 0 {
        0.0
    } else {
        a.intersection(b).count() as f64 / union as f64
    }
}

fn priority_order(items: &[Scored], utterances_len: usize) -> Vec<usize> {
    let n = items.len();
    if n <= 2 {
        return (0..n).collect();
    }
    let mut base: Vec<usize> = (0..n).collect();
    let first_ev = items[0].ev;
    let first_meta = metadata_score(&items[0].item);
    let uniform = items
        .iter()
        .all(|s| (s.ev - first_ev).abs() < 1e-6 && metadata_score(&s.item) == first_meta);
    if !uniform {
        base.sort_by(|&a, &b| {
            items[b]
                .ev
                .total_cmp(&items[a].ev)
                .then_with(|| metadata_score(&items[b].item).cmp(&metadata_score(&items[a].item)))
                .then_with(|| a.cmp(&b))
        });
    }
    if utterances_len < 16 {
        if !uniform {
            return base;
        }
        let mut order = Vec::with_capacity(n);
        let mut used = vec![false; n];
        for idx in [0, n - 1] {
            order.push(idx);
            used[idx] = true;
        }
        let mut step = n / 2;
        while step > 0 {
            let mut idx = step;
            while idx < n {
                if !used[idx] {
                    order.push(idx);
                    used[idx] = true;
                }
                idx += step;
            }
            step /= 2;
        }
        for (idx, &taken) in used.iter().enumerate() {
            if !taken {
                order.push(idx);
            }
        }
        return order;
    }

    // Чередуем кандидатов по четвертям Q1..Q4, чтобы длинное начало не съедало всю квоту.
    let mut by_q: [Vec<usize>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for idx in base {
        let q = items[idx]
            .item
            .source_turns
            .first()
            .map(|&t| (t.saturating_mul(4) / utterances_len).min(3))
            .unwrap_or(0);
        by_q[q].push(idx);
    }
    let mut order = Vec::with_capacity(n);
    let mut pos = 0usize;
    while order.len() < n {
        let mut added = false;
        for q_list in &by_q {
            if let Some(&idx) = q_list.get(pos) {
                order.push(idx);
                added = true;
            }
        }
        if !added {
            break;
        }
        pos += 1;
    }
    order
}

pub(super) fn cap(
    sections: &mut [Vec<Scored>],
    specs: &[ParsedSection],
    detail: Detail,
    transcript_chars: usize,
    utterances_len: usize,
) -> usize {
    let before: usize = sections.iter().map(Vec::len).sum();
    let (max, brief_cap, questions_cap) = detail.item_budget(transcript_chars);
    let mut selected: HashSet<(usize, usize)> = HashSet::new();
    let task_ids = &["tasks", "next_steps", "todo"][..];
    let is_task = |spec: &ParsedSection| {
        spec.role == SectionRole::Task || task_ids.contains(&spec.id.as_str())
    };
    let is_decision =
        |spec: &ParsedSection| spec.role == SectionRole::Decision || spec.id == "decisions";
    let is_questions =
        |spec: &ParsedSection| matches!(spec.id.as_str(), "questions" | "open_topics");
    let section_cap = |spec: &ParsedSection| -> usize {
        if spec.id == "brief" {
            brief_cap
        } else if is_questions(spec) {
            questions_cap
        } else {
            usize::MAX
        }
    };
    let count_sec = |selected: &HashSet<(usize, usize)>, sec_idx: usize| -> usize {
        selected.iter().filter(|&&(s, _)| s == sec_idx).count()
    };
    // Первый пункт каждой непустой секции: ни один раздел не исчезает целиком.
    for step in 0..5 {
        for (section_index, spec) in specs.iter().enumerate() {
            if selected.len() >= max {
                break;
            }
            let target = match step {
                0 => is_task(spec),
                1 => is_decision(spec),
                2 => spec.id == "questions",
                3 => spec.id == "brief",
                _ => {
                    !is_task(spec)
                        && !is_decision(spec)
                        && !matches!(spec.id.as_str(), "questions" | "brief")
                }
            };
            if target && !sections[section_index].is_empty() && section_cap(spec) > 0 {
                selected.insert((section_index, 0));
            }
        }
    }
    // В длинных встречах защищаем охват Q1..Q4 до обрезки brief/questions по их квотам,
    // чтобы середина или конец созвона не выпадали при хронологическом порядке.
    if utterances_len >= 16 {
        let item_quarter = |item: &SummaryItem| {
            item.source_turns
                .first()
                .map(|&t| (t.saturating_mul(4) / utterances_len).min(3))
        };
        let mut covered_q = [false; 4];
        for &(sec, idx) in &selected {
            if let Some(q) = item_quarter(&sections[sec][idx].item) {
                covered_q[q] = true;
            }
        }
        for (q, &covered) in covered_q.iter().enumerate() {
            if covered || selected.len() >= max {
                continue;
            }
            let mut best: Option<(usize, usize, f64)> = None;
            for (sec, items) in sections.iter().enumerate() {
                if count_sec(&selected, sec) >= section_cap(&specs[sec]) {
                    continue;
                }
                for (idx, scored) in items.iter().enumerate() {
                    if selected.contains(&(sec, idx)) {
                        continue;
                    }
                    if item_quarter(&scored.item) == Some(q)
                        && best.is_none_or(|(_, _, prev_ev)| scored.ev > prev_ev)
                    {
                        best = Some((sec, idx, scored.ev));
                    }
                }
            }
            if let Some((sec, idx, _)) = best {
                selected.insert((sec, idx));
            }
        }
    }
    // Квоты для задач и решений не дают одной секции съесть весь бюджет встречи.
    let task_quota = (max / 3).max(5).min(max);
    let mut tasks_selected: usize = selected
        .iter()
        .filter(|&&(sec, _)| is_task(&specs[sec]))
        .count();
    for (section_index, spec) in specs.iter().enumerate() {
        if !is_task(spec) {
            continue;
        }
        for item_index in priority_order(&sections[section_index], utterances_len) {
            if selected.len() >= max || tasks_selected >= task_quota {
                break;
            }
            if selected.insert((section_index, item_index)) {
                tasks_selected += 1;
            }
        }
    }
    let decision_quota = (max / 3).max(4).min(max);
    let mut decisions_selected: usize = selected
        .iter()
        .filter(|&&(sec, _)| is_decision(&specs[sec]))
        .count();
    for (section_index, spec) in specs.iter().enumerate() {
        if !is_decision(spec) {
            continue;
        }
        for item_index in priority_order(&sections[section_index], utterances_len) {
            if selected.len() >= max || decisions_selected >= decision_quota {
                break;
            }
            if selected.insert((section_index, item_index)) {
                decisions_selected += 1;
            }
        }
    }
    let max_depth = sections.iter().map(Vec::len).max().unwrap_or(0);
    for depth in 1..max_depth {
        if selected.len() >= max {
            break;
        }
        for (section_index, spec) in specs.iter().enumerate() {
            if selected.len() >= max {
                break;
            }
            if is_task(spec) || is_decision(spec) || is_questions(spec) || spec.id == "brief" {
                continue;
            }
            if depth < sections[section_index].len() {
                selected.insert((section_index, depth));
            }
        }
    }
    for (is_target, sec_cap) in [(true, brief_cap), (false, questions_cap)] {
        for (section_index, spec) in specs.iter().enumerate() {
            let matches_group = if is_target {
                spec.id == "brief"
            } else {
                is_questions(spec)
            };
            if !matches_group {
                continue;
            }
            let mut count = count_sec(&selected, section_index);
            for item_index in priority_order(&sections[section_index], utterances_len) {
                if selected.len() >= max || count >= sec_cap {
                    break;
                }
                if selected.insert((section_index, item_index)) {
                    count += 1;
                }
            }
        }
    }
    if selected.len() < max {
        let mut rest: Vec<(usize, usize, f64)> = sections
            .iter()
            .enumerate()
            .flat_map(|(i, items)| {
                items
                    .iter()
                    .enumerate()
                    .map(move |(j, scored)| (i, j, scored.ev))
            })
            .filter(|(i, j, _)| !selected.contains(&(*i, *j)))
            .collect();
        rest.sort_by(|a, b| b.2.total_cmp(&a.2));
        for (i, j, _) in rest {
            if selected.len() >= max {
                break;
            }
            if count_sec(&selected, i) >= section_cap(&specs[i]) {
                continue;
            }
            selected.insert((i, j));
        }
    }
    for (i, items) in sections.iter_mut().enumerate() {
        let mut index = 0;
        items.retain(|_| {
            let keep = selected.contains(&(i, index));
            index += 1;
            keep
        });
    }
    before - sections.iter().map(Vec::len).sum::<usize>()
}
