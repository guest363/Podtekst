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
    for candidate in items.drain(..) {
        let tokens = text::stem_set(&candidate.item.text);
        let cand_nums = super::rules::numeric_tokens(&candidate.item.text);
        let duplicate = kept.iter_mut().find(|existing| {
            let shared_turn = shares_source_turn(&candidate.item, &existing.item);
            if !shared_turn {
                // Пункты из разных реплик с разными явными числами (этап 1 vs 2) — не дубли.
                let ex_nums = super::rules::numeric_tokens(&existing.item.text);
                if !cand_nums.is_empty() && !ex_nums.is_empty() && cand_nums != ex_nums {
                    return false;
                }
            }
            let other = text::stem_set(&existing.item.text);
            let j = jaccard(&tokens, &other);
            if j >= 0.8 {
                return true;
            }
            if !lexical_shared || !shared_turn || tokens.is_empty() || other.is_empty() {
                return false;
            }
            let inter = tokens.intersection(&other).count();
            let containment = inter as f64 / tokens.len().min(other.len()).max(1) as f64;
            if role == SectionRole::Status {
                inter >= 3 && (containment >= 0.60 || j >= 0.45)
            } else {
                inter >= 4 && containment >= 0.60
            }
        });
        match duplicate {
            Some(existing) if better_scored(&candidate, existing) => *existing = candidate,
            Some(_) => {}
            None => kept.push(candidate),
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
    let mut pair_indices: Vec<(usize, usize, usize, usize)> = Vec::new();
    for (sec_idx, group) in sections.iter().enumerate() {
        for i in 0..group.len() {
            for j in (i + 1)..group.len() {
                if shares_source_turn(&group[i].item, &group[j].item) {
                    pair_indices.push((sec_idx, i, sec_idx, j));
                }
            }
        }
    }
    let priority = status_priority(specs);
    for (pos, &hi_sec) in priority.iter().enumerate() {
        for &lo_sec in priority.iter().skip(pos + 1) {
            for i in 0..sections[hi_sec].len() {
                for j in 0..sections[lo_sec].len() {
                    if shares_source_turn(&sections[hi_sec][i].item, &sections[lo_sec][j].item) {
                        pair_indices.push((hi_sec, i, lo_sec, j));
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
    for (sec_idx, group) in sections.iter_mut().enumerate() {
        let mut idx = 0usize;
        group.retain(|_| {
            let keep = !drop_set.contains(&(sec_idx, idx));
            idx += 1;
            keep
        });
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
    if let Some(brief) = specs.iter().position(|s| s.id == "brief") {
        // Модель любит 10+ пунктов «Кратко»; оставляем только главное,
        // чтобы шум не вытеснял задачи/решения.
        sections[brief].truncate(brief_cap);
    }
    for (idx, spec) in specs.iter().enumerate() {
        if matches!(spec.id.as_str(), "questions" | "open_topics") {
            sections[idx].truncate(questions_cap);
        }
    }
    let mut selected: HashSet<(usize, usize)> = HashSet::new();
    let task_ids = &["tasks", "next_steps", "todo"][..];
    let is_task = |spec: &ParsedSection| {
        spec.role == SectionRole::Task || task_ids.contains(&spec.id.as_str())
    };
    let is_decision =
        |spec: &ParsedSection| spec.role == SectionRole::Decision || spec.id == "decisions";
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
            if target && !sections[section_index].is_empty() {
                selected.insert((section_index, 0));
            }
        }
    }
    // В длинных встречах защищаем хотя бы по одному пункту из каждой четверти Q1..Q4,
    // чтобы середина или конец созвона не выпадали при заполнении квот.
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
            if is_task(spec)
                || is_decision(spec)
                || matches!(spec.id.as_str(), "questions" | "brief")
            {
                continue;
            }
            if depth < sections[section_index].len() {
                selected.insert((section_index, depth));
            }
        }
    }
    for ids in [&["brief"][..], &["questions"][..]] {
        for (section_index, spec) in specs.iter().enumerate() {
            if !ids.contains(&spec.id.as_str()) {
                continue;
            }
            for item_index in 1..sections[section_index].len() {
                if selected.len() >= max {
                    break;
                }
                selected.insert((section_index, item_index));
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
