use std::collections::HashSet;
use std::path::Path;

use serde::Deserialize;
use unicode_normalization::UnicodeNormalization;

const NO_TOKEN: u32 = u32::MAX;
const EMPTY_NODE: u32 = u32::MAX;
const DEFAULT_UNK_PENALTY: f64 = 10.0;

#[derive(Deserialize)]
struct TokenizerJson {
    #[serde(default)]
    added_tokens: Vec<AddedTokenJson>,
    #[serde(default)]
    normalizer: Option<serde_json::Value>,
    #[serde(default)]
    pre_tokenizer: Option<serde_json::Value>,
    model: ModelJson,
}

#[derive(Deserialize)]
struct AddedTokenJson {
    id: usize,
    content: String,
    #[serde(default)]
    special: bool,
}

#[derive(Deserialize)]
struct ModelJson {
    #[serde(rename = "type")]
    model_type: String,
    #[serde(default)]
    unk_id: Option<usize>,
    vocab: Vec<(String, f64)>,
}

struct TrieNode {
    byte: u8,
    first_child: u32,
    next_sibling: u32,
    token_id: u32,
    score: f64,
}

#[derive(Clone, Copy)]
struct ViterbiCell {
    prev: usize,
    token_id: u32,
    score: f64,
    reached: bool,
}

/// Токенизатор SentencePiece Unigram из `tokenizer.json` для XLM-R / BGE-M3.
pub struct UnigramTokenizer {
    trie: Vec<TrieNode>,
    bos_id: i64,
    pad_id: i64,
    eos_id: i64,
    unk_id: u32,
    unk_score: f64,
    vocab_size: usize,
    replacement: char,
    add_prefix_space: bool,
    split_metaspace: bool,
    lowercase: bool,
}

impl UnigramTokenizer {
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|err| format!("Ошибка чтения tokenizer.json {}: {err}", path.display()))?;
        Self::from_json_str(&raw)
    }

    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let parsed: TokenizerJson =
            serde_json::from_str(raw).map_err(|err| format!("Ошибка JSON токенизатора: {err}"))?;
        if parsed.model.model_type != "Unigram" {
            return Err(format!(
                "Неподдерживаемый тип токенизатора: {}",
                parsed.model.model_type
            ));
        }
        if parsed.model.vocab.is_empty() {
            return Err("Пустой словарь Unigram".to_string());
        }

        let bos_id = find_special_id(&parsed, "<s>").unwrap_or(0);
        let pad_id = find_special_id(&parsed, "<pad>").unwrap_or(1);
        let eos_id = find_special_id(&parsed, "</s>").unwrap_or(2);
        let unk_id = parsed
            .model
            .unk_id
            .or_else(|| find_special_id(&parsed, "<unk>"))
            .unwrap_or(3);

        let mut skip_ids: HashSet<usize> = parsed
            .added_tokens
            .iter()
            .filter(|t| t.special)
            .map(|t| t.id)
            .collect();
        skip_ids.extend([bos_id, pad_id, eos_id, unk_id]);

        let mut min_score = 0.0_f64;
        let mut trie = vec![TrieNode {
            byte: 0,
            first_child: EMPTY_NODE,
            next_sibling: EMPTY_NODE,
            token_id: NO_TOKEN,
            score: 0.0,
        }];

        for (idx, (piece, score)) in parsed.model.vocab.iter().enumerate() {
            if piece.is_empty() || !score.is_finite() || skip_ids.contains(&idx) {
                continue;
            }
            if *score < min_score {
                min_score = *score;
            }
            if let Ok(token_id) = u32::try_from(idx) {
                insert_piece(&mut trie, piece.as_bytes(), token_id, *score);
            }
        }

        let (replacement, add_prefix_space, split_metaspace) =
            extract_metaspace(parsed.pre_tokenizer.as_ref());
        let lowercase = has_lowercase_normalizer(parsed.normalizer.as_ref());
        let vocab_size = parsed.model.vocab.len();

        Ok(Self {
            trie,
            bos_id: bos_id as i64,
            pad_id: pad_id as i64,
            eos_id: eos_id as i64,
            unk_id: u32::try_from(unk_id).unwrap_or(3),
            unk_score: min_score - DEFAULT_UNK_PENALTY,
            vocab_size,
            replacement,
            add_prefix_space,
            split_metaspace,
            lowercase,
        })
    }

    pub fn pad_id(&self) -> i64 {
        self.pad_id
    }

    pub fn vocab_size(&self) -> usize {
        self.vocab_size
    }

    pub fn encode_single(&self, text: &str, max_len: usize) -> Vec<i64> {
        let ids = self.encode_text(text);
        let take = ids.len().min(max_len.saturating_sub(2));
        let mut out = Vec::with_capacity(take + 2);
        out.push(self.bos_id);
        out.extend_from_slice(&ids[..take]);
        out.push(self.eos_id);
        out
    }

    pub fn encode_pair(&self, query: &str, document: &str, max_len: usize) -> Vec<i64> {
        let q_ids = self.encode_text(query);
        let d_ids = self.encode_text(document);
        self.pack_pair(&q_ids, &d_ids, max_len)
    }

    pub fn pack_pair(&self, q_ids: &[i64], d_ids: &[i64], max_len: usize) -> Vec<i64> {
        let budget = max_len.saturating_sub(4);
        let (q_len, d_len) = if q_ids.len() + d_ids.len() > budget {
            let max_q = (budget / 2)
                .max(budget.saturating_sub(d_ids.len()))
                .min(q_ids.len());
            let max_d = budget.saturating_sub(max_q).min(d_ids.len());
            (max_q, max_d)
        } else {
            (q_ids.len(), d_ids.len())
        };

        let mut out = Vec::with_capacity(q_len + d_len + 4);
        out.push(self.bos_id);
        out.extend_from_slice(&q_ids[..q_len]);
        out.push(self.eos_id);
        out.push(self.eos_id);
        out.extend_from_slice(&d_ids[..d_len]);
        out.push(self.eos_id);
        out
    }

    pub fn encode_text(&self, text: &str) -> Vec<i64> {
        let mut normalized: String = text.nfkc().collect();
        if self.lowercase {
            normalized = normalized.to_lowercase();
        }

        let words: Vec<&str> = normalized.split_whitespace().collect();
        if words.is_empty() {
            return Vec::new();
        }

        let mut out = Vec::new();
        if self.split_metaspace {
            let mut segment = String::new();
            for (idx, word) in words.iter().enumerate() {
                segment.clear();
                if idx > 0 || self.add_prefix_space {
                    segment.push(self.replacement);
                }
                segment.push_str(word);
                self.encode_segment(&segment, &mut out);
            }
        } else {
            let mut full = String::with_capacity(normalized.len() + 4);
            for (idx, word) in words.iter().enumerate() {
                if idx > 0 || self.add_prefix_space {
                    full.push(self.replacement);
                }
                full.push_str(word);
            }
            self.encode_segment(&full, &mut out);
        }
        out
    }

    fn encode_segment(&self, segment: &str, out: &mut Vec<i64>) {
        let bytes = segment.as_bytes();
        let n = bytes.len();
        if n == 0 {
            return;
        }

        let mut dp = vec![
            ViterbiCell {
                prev: 0,
                token_id: self.unk_id,
                score: f64::NEG_INFINITY,
                reached: false,
            };
            n + 1
        ];
        dp[0].score = 0.0;
        dp[0].reached = true;

        for (i, ch) in segment.char_indices() {
            let base = dp[i];
            if !base.reached {
                continue;
            }

            let mut node_idx = 0usize;
            for (rel, &byte) in bytes[i..].iter().enumerate() {
                let Some(next_node) = find_child(&self.trie, node_idx, byte) else {
                    break;
                };
                node_idx = next_node;
                let node = &self.trie[node_idx];
                if node.token_id != NO_TOKEN {
                    let j = i + rel + 1;
                    let cand = base.score + node.score;
                    if !dp[j].reached || cand > dp[j].score {
                        dp[j] = ViterbiCell {
                            prev: i,
                            token_id: node.token_id,
                            score: cand,
                            reached: true,
                        };
                    }
                }
            }

            let j = i + ch.len_utf8();
            let unk_cand = base.score + self.unk_score;
            if !dp[j].reached || unk_cand > dp[j].score {
                dp[j] = ViterbiCell {
                    prev: i,
                    token_id: self.unk_id,
                    score: unk_cand,
                    reached: true,
                };
            }
        }

        let mut reversed = Vec::new();
        let mut cursor = n;
        while cursor > 0 {
            let cell = dp[cursor];
            if !cell.reached {
                break;
            }
            reversed.push(cell.token_id);
            cursor = cell.prev;
        }

        let mut prev_unk = false;
        for id in reversed.into_iter().rev() {
            let is_unk = id == self.unk_id;
            if is_unk && prev_unk {
                continue;
            }
            prev_unk = is_unk;
            out.push(i64::from(id));
        }
    }
}

fn find_special_id(parsed: &TokenizerJson, content: &str) -> Option<usize> {
    parsed
        .added_tokens
        .iter()
        .find(|t| t.content == content)
        .map(|t| t.id)
        .or_else(|| parsed.model.vocab.iter().position(|(p, _)| p == content))
}

fn find_child(trie: &[TrieNode], parent: usize, byte: u8) -> Option<usize> {
    let mut cur = trie[parent].first_child;
    while cur != EMPTY_NODE {
        let idx = cur as usize;
        if trie[idx].byte == byte {
            return Some(idx);
        }
        cur = trie[idx].next_sibling;
    }
    None
}

fn insert_piece(trie: &mut Vec<TrieNode>, piece: &[u8], token_id: u32, score: f64) {
    let mut cur = 0usize;
    for &b in piece {
        if let Some(child) = find_child(trie, cur, b) {
            cur = child;
        } else {
            let new_idx = trie.len() as u32;
            let first = trie[cur].first_child;
            trie.push(TrieNode {
                byte: b,
                first_child: EMPTY_NODE,
                next_sibling: first,
                token_id: NO_TOKEN,
                score: 0.0,
            });
            trie[cur].first_child = new_idx;
            cur = new_idx as usize;
        }
    }
    if trie[cur].token_id == NO_TOKEN || score > trie[cur].score {
        trie[cur].token_id = token_id;
        trie[cur].score = score;
    }
}

pub(crate) fn extract_metaspace(value: Option<&serde_json::Value>) -> (char, bool, bool) {
    let Some(val) = value else {
        return ('▁', true, true);
    };
    if let Some(found) = find_pretokenizer_node(val, "Metaspace") {
        let replacement = found
            .get("replacement")
            .and_then(|v| v.as_str())
            .and_then(|s| s.chars().next())
            .unwrap_or('▁');
        let add_prefix = found
            .get("prepend_scheme")
            .and_then(|v| v.as_str())
            .map(|scheme| scheme != "never")
            .or_else(|| found.get("add_prefix_space").and_then(|v| v.as_bool()))
            .unwrap_or(true);
        let split = found.get("split").and_then(|v| v.as_bool()).unwrap_or(true);
        return (replacement, add_prefix, split);
    }
    ('▁', true, true)
}

pub(crate) fn find_pretokenizer_node<'a>(
    val: &'a serde_json::Value,
    target_type: &str,
) -> Option<&'a serde_json::Value> {
    let kind = val.get("type").and_then(|v| v.as_str())?;
    if kind == target_type {
        return Some(val);
    }
    if kind == "Sequence" {
        let items = val.get("pretokenizers")?.as_array()?;
        return items
            .iter()
            .find_map(|item| find_pretokenizer_node(item, target_type));
    }
    None
}

pub(crate) fn has_lowercase_normalizer(val: Option<&serde_json::Value>) -> bool {
    let Some(node) = val else {
        return false;
    };
    if node.get("type").and_then(|v| v.as_str()) == Some("Lowercase") {
        return true;
    }
    if node.get("lowercase").and_then(|v| v.as_bool()) == Some(true) {
        return true;
    }
    node.get("normalizers")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| arr.iter().any(|item| has_lowercase_normalizer(Some(item))))
}

#[cfg(test)]
mod tests {
    use super::UnigramTokenizer;

    fn sample_tokenizer() -> UnigramTokenizer {
        let raw = r#"{
            "added_tokens": [
                {"id": 0, "content": "<s>", "special": true},
                {"id": 1, "content": "<pad>", "special": true},
                {"id": 2, "content": "</s>", "special": true},
                {"id": 3, "content": "<unk>", "special": true}
            ],
            "pre_tokenizer": {
                "type": "Metaspace",
                "replacement": "▁",
                "add_prefix_space": true,
                "split": true
            },
            "model": {
                "type": "Unigram",
                "unk_id": 3,
                "vocab": [
                    ["<s>", 0.0],
                    ["<pad>", 0.0],
                    ["</s>", 0.0],
                    ["<unk>", 0.0],
                    ["▁привет", -1.2],
                    ["▁при", -2.5],
                    ["вет", -2.4],
                    ["▁мир", -1.1],
                    [",", -0.8],
                    ["!", -0.9],
                    ["?", -1.0]
                ]
            }
        }"#;
        UnigramTokenizer::from_json_str(raw).expect("валидный тестовый словарь")
    }

    #[test]
    fn encodes_xlmr_pair_with_double_eos_separator() {
        let tok = sample_tokenizer();
        let ids = tok.encode_pair("привет,", "мир!", 64);
        assert_eq!(ids, vec![0, 4, 8, 2, 2, 7, 9, 2]);
    }

    #[test]
    fn prefers_higher_probability_segmentation_and_fuses_unk() {
        let tok = sample_tokenizer();
        let ids = tok.encode_text("привет xyz!");
        assert_eq!(ids, vec![4, 3, 9]);
    }

    #[test]
    fn special_literal_in_text_is_not_matched_as_special_id() {
        let tok = sample_tokenizer();
        let ids = tok.encode_text("</s>");
        assert!(!ids.contains(&2));
    }

    #[test]
    fn truncates_long_document_preserving_pair_markers() {
        let tok = sample_tokenizer();
        let long_doc = vec!["мир!"; 20].join(" ");
        let ids = tok.encode_pair("привет", &long_doc, 10);
        assert_eq!(ids.len(), 10);
        assert_eq!(ids[0], 0);
        assert_eq!(ids[1], 4);
        assert_eq!(ids[2], 2);
        assert_eq!(ids[3], 2);
        assert_eq!(ids[9], 2);
    }
}
