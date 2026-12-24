use std::collections::HashSet;

use crate::hotwords::{normalize_term, parse_hotwords};

pub(super) fn unk_token_id(vocab: &[String]) -> Option<usize> {
    vocab.iter().position(|p| p == "<unk>")
}

pub(super) fn is_char_vocab(vocab: &[String]) -> bool {
    !vocab.iter().any(|p| p.starts_with('▁')) && vocab.iter().any(|p| p == " ")
}

pub(super) fn parse_vocab_line(line: &str) -> Option<(usize, String)> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    // Контракт GigaAM-v4 CTC: пробел хранится строкой `"  0"`, split_whitespace его теряет.
    let (piece, id_s) = line.rsplit_once([' ', '\t'])?;
    if piece.is_empty() {
        return None;
    }
    let id = id_s.trim().parse::<usize>().ok()?;
    Some((id, piece.to_string()))
}

fn tokenize_char_variant(text: &str, vocab: &[String]) -> Option<Vec<i64>> {
    let mut ids = Vec::new();
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for ch in collapsed.chars() {
        let s = ch.to_string();
        ids.push(vocab.iter().position(|p| *p == s)? as i64);
    }
    (!ids.is_empty()).then_some(ids)
}

fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = first.to_uppercase().to_string();
    out.push_str(chars.as_str());
    out
}

fn tokenize_char_term(term: &str, vocab: &[String]) -> Vec<Vec<i64>> {
    let mut candidates = Vec::new();
    let norm = normalize_term(term);
    if !norm.is_empty() {
        candidates.push(norm.clone());
        let cap = capitalize_first(&norm);
        if cap != norm {
            candidates.push(cap);
        }
    }
    let raw = term.split_whitespace().collect::<Vec<_>>().join(" ");
    if !raw.is_empty() && !candidates.contains(&raw) {
        candidates.push(raw.clone());
    }
    let raw_lower = raw.to_lowercase();
    if !raw_lower.is_empty() && !candidates.contains(&raw_lower) {
        candidates.push(raw_lower.clone());
        let cap = capitalize_first(&raw_lower);
        if !candidates.contains(&cap) {
            candidates.push(cap);
        }
    }
    let mut out = Vec::new();
    for cand in candidates {
        if let Some(ids) = tokenize_char_variant(&cand, vocab) {
            if !out.contains(&ids) {
                out.push(ids);
            }
        }
    }
    out
}

fn tokenize_greedy(term: &str, vocab: &[String]) -> Option<Vec<i64>> {
    let sep = vocab.iter().position(|p| p == "▁")? as i64;
    let mut ids = Vec::new();
    for word in normalize_term(term).split(' ').filter(|w| !w.is_empty()) {
        let chars: Vec<char> = word.chars().collect();
        let mut pos = 0;
        let mut first = true;
        while pos < chars.len() {
            let mut best: Option<(usize, i64)> = None;
            for (id, piece) in vocab.iter().enumerate() {
                let bare = piece.strip_prefix('▁').unwrap_or(piece);
                if bare.is_empty() {
                    continue;
                }
                if first && !piece.starts_with('▁') {
                    continue;
                }
                if !first && piece.starts_with('▁') {
                    continue;
                }
                let blen = bare.chars().count();
                if pos + blen > chars.len() {
                    continue;
                }
                if chars[pos..pos + blen].iter().copied().eq(bare.chars())
                    && best.map(|(l, _)| blen > l).unwrap_or(true)
                {
                    best = Some((blen, id as i64));
                }
            }
            match best {
                Some((l, id)) => {
                    ids.push(id);
                    pos += l;
                }
                None if first => ids.push(sep),
                None => return None,
            }
            first = false;
        }
    }
    if ids.is_empty() {
        None
    } else {
        Some(ids)
    }
}

fn tokenize_chars(term: &str, vocab: &[String]) -> Option<Vec<i64>> {
    let sep = vocab.iter().position(|p| p == "▁")? as i64;
    let mut ids = Vec::new();
    for word in normalize_term(term).split(' ').filter(|w| !w.is_empty()) {
        ids.push(sep);
        for ch in word.chars() {
            let s = ch.to_string();
            ids.push(vocab.iter().position(|p| *p == s)? as i64);
        }
    }
    if ids.is_empty() {
        None
    } else {
        Some(ids)
    }
}

pub(super) fn tokenize_term(term: &str, vocab: &[String]) -> Vec<Vec<i64>> {
    if is_char_vocab(vocab) {
        return tokenize_char_term(term, vocab);
    }
    let mut out = Vec::new();
    for v in [tokenize_greedy(term, vocab), tokenize_chars(term, vocab)]
        .into_iter()
        .flatten()
    {
        if !out.contains(&v) {
            out.push(v);
        }
    }
    out
}

/// Уникальные последовательности токенов словаря: дубли алиасов иначе суммируют бонус в beam search.
pub(super) fn build_hotword_ids(hotwords: &[String], vocab: &[String]) -> (Vec<Vec<i64>>, usize) {
    let mut hw_ids = Vec::new();
    let mut seen = HashSet::new();
    let mut skipped = 0usize;
    let char_mode = is_char_vocab(vocab);
    for e in parse_hotwords(hotwords) {
        let term = if char_mode {
            e.to_display.as_str()
        } else {
            e.boost.as_str()
        };
        let variants = tokenize_term(term, vocab);
        if variants.is_empty() {
            skipped += 1;
            continue;
        }
        for v in variants {
            if seen.insert(v.clone()) {
                hw_ids.push(v);
            }
        }
    }
    (hw_ids, skipped)
}
