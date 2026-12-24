use super::tokenize::unk_token_id;

fn is_punct_boundary(piece: &str) -> bool {
    matches!(
        piece,
        "." | "," | "!" | "?" | ":" | ";" | "\"" | "—" | "«" | "»"
    )
}

pub(super) fn build_word_boundaries(vocab: &[String]) -> Vec<bool> {
    let unk = unk_token_id(vocab);
    vocab
        .iter()
        .enumerate()
        .map(|(idx, piece)| {
            Some(idx) == unk || piece == " " || piece.starts_with('▁') || is_punct_boundary(piece)
        })
        .collect()
}

pub(super) fn is_word_boundary_fast(id: i64, boundaries: &[bool]) -> bool {
    usize::try_from(id)
        .ok()
        .and_then(|idx| boundaries.get(idx).copied())
        .unwrap_or(false)
}

pub(super) fn contains_seq(
    hay: &[i64],
    needle: &[i64],
    boundaries: &[bool],
    char_mode: bool,
) -> bool {
    if needle.is_empty() || needle.len() > hay.len() {
        return false;
    }
    hay.windows(needle.len()).enumerate().any(|(i, w)| {
        w == needle
            && (!char_mode || i == 0 || is_word_boundary_fast(hay[i - 1], boundaries))
            && hay
                .get(i + needle.len())
                .map(|&id| is_word_boundary_fast(id, boundaries))
                .unwrap_or(true)
    })
}

pub(super) struct TrieNode {
    pub(super) children: Vec<(i64, usize)>,
    pub(super) terminal_id: Option<usize>,
    pub(super) min_end_depth: usize,
}

pub(super) struct HotwordTrie {
    pub(super) nodes: Vec<TrieNode>,
}

impl HotwordTrie {
    pub(super) fn build(hotword_ids: &[Vec<i64>]) -> Self {
        let mut nodes = vec![TrieNode {
            children: Vec::new(),
            terminal_id: None,
            min_end_depth: usize::MAX,
        }];
        for (idx, hw) in hotword_ids.iter().enumerate() {
            if hw.is_empty() {
                continue;
            }
            let len = hw.len();
            let mut cur = 0;
            nodes[cur].min_end_depth = nodes[cur].min_end_depth.min(len);
            for &tok in hw {
                let next = match nodes[cur].children.binary_search_by_key(&tok, |(k, _)| *k) {
                    Ok(pos) => nodes[cur].children[pos].1,
                    Err(pos) => {
                        let id = nodes.len();
                        nodes.push(TrieNode {
                            children: Vec::new(),
                            terminal_id: None,
                            min_end_depth: usize::MAX,
                        });
                        nodes[cur].children.insert(pos, (tok, id));
                        id
                    }
                };
                cur = next;
                nodes[cur].min_end_depth = nodes[cur].min_end_depth.min(len);
            }
            if nodes[cur].terminal_id.is_none() {
                nodes[cur].terminal_id = Some(idx);
            }
        }
        Self { nodes }
    }
}

/// Активное состояние trie для одного beam-префикса: живые начала совпадений и
/// уже засчитанные термины. Расширение токеном стоит O(живых начал), а не O(префикса).
#[derive(Clone)]
pub(super) struct TrieState {
    /// (позиция начала совпадения, узел trie после префикса от этого начала)
    active: Vec<(u32, u32)>,
    /// Биты по terminal_id: каждый хотворд засчитывается один раз на префикс.
    completed: Vec<u64>,
    completed_count: u32,
}

impl TrieState {
    pub(super) fn new(hotwords: usize) -> Self {
        Self {
            active: Vec::new(),
            completed: vec![0; hotwords.div_ceil(64)],
            completed_count: 0,
        }
    }

    fn mark(&mut self, terminal: usize) -> bool {
        let word = &mut self.completed[terminal / 64];
        let bit = 1u64 << (terminal % 64);
        let seen = *word & bit != 0;
        *word |= bit;
        seen
    }

    fn seen(&self, terminal: usize) -> bool {
        self.completed[terminal / 64] & (1u64 << (terminal % 64)) != 0
    }

    pub(super) fn advance(
        &mut self,
        trie: &HotwordTrie,
        prefix: &[i64],
        token: i64,
        boundaries: &[bool],
        char_mode: bool,
    ) {
        let pos = prefix.len();
        let boundary_after = is_word_boundary_fast(token, boundaries);
        let mut next: Vec<(u32, u32)> = Vec::new();
        for index in 0..self.active.len() {
            let (start, node) = self.active[index];
            let trie_node = &trie.nodes[node as usize];
            if let Some(tid) = trie_node.terminal_id {
                if boundary_after && !self.mark(tid) {
                    self.completed_count += 1;
                }
            }
            if let Ok(child) = trie_node
                .children
                .binary_search_by_key(&token, |(key, _)| *key)
            {
                next.push((start, trie_node.children[child].1 as u32));
            }
        }
        let can_start =
            !char_mode || pos == 0 || is_word_boundary_fast(prefix[pos - 1], boundaries);
        if can_start {
            if let Ok(child) = trie.nodes[0]
                .children
                .binary_search_by_key(&token, |(key, _)| *key)
            {
                next.push((pos as u32, trie.nodes[0].children[child].1 as u32));
            }
        }
        self.active = next;
    }

    pub(super) fn bonus(&self, trie: &HotwordTrie, len: usize, bonus: f32) -> f32 {
        let mut best_lookahead = 0.0f32;
        for &(start, node) in &self.active {
            let trie_node = &trie.nodes[node as usize];
            if let Some(tid) = trie_node.terminal_id {
                if !self.seen(tid) {
                    best_lookahead = best_lookahead.max(bonus);
                }
            } else {
                let step = len - start as usize;
                let frac = step as f32 / trie_node.min_end_depth.max(1) as f32;
                best_lookahead = best_lookahead.max(bonus * frac);
            }
        }
        self.completed_count as f32 * bonus + best_lookahead
    }
}
