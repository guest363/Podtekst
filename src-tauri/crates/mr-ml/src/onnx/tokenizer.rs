use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::Deserialize;
use unicode_normalization::UnicodeNormalization;

use super::unigram::{
    extract_metaspace, find_pretokenizer_node, has_lowercase_normalizer, UnigramTokenizer,
};
use super::whisper::{gpt2_byte_tables, gpt2_pretokenize};

const UNMAPPED_SYM: u32 = u32::MAX;

#[derive(Deserialize)]
struct TokenizerHeader {
    model: ModelTypeOnly,
}

#[derive(Deserialize)]
struct ModelTypeOnly {
    #[serde(rename = "type")]
    model_type: String,
}

#[derive(Deserialize)]
struct BpeTokenizerJson {
    #[serde(default)]
    added_tokens: Vec<BpeAddedToken>,
    #[serde(default)]
    normalizer: Option<serde_json::Value>,
    #[serde(default)]
    pre_tokenizer: Option<serde_json::Value>,
    #[serde(default)]
    post_processor: Option<serde_json::Value>,
    model: BpeModelJson,
}

#[derive(Deserialize)]
struct BpeAddedToken {
    id: i64,
    content: String,
    #[serde(default)]
    special: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum MergeEntry {
    Str(String),
    Pair(String, String),
}

#[derive(Deserialize)]
struct BpeModelJson {
    #[serde(rename = "type")]
    model_type: String,
    #[serde(default)]
    unk_token: Option<String>,
    #[serde(default)]
    continuing_subword_prefix: Option<String>,
    #[serde(default)]
    end_of_word_suffix: Option<String>,
    #[serde(default)]
    fuse_unk: bool,
    #[serde(default)]
    byte_fallback: bool,
    vocab: HashMap<String, i64>,
    #[serde(default)]
    merges: Vec<MergeEntry>,
}

enum PreTokenizerKind {
    ByteLevel {
        add_prefix_space: bool,
        use_regex: bool,
    },
    Metaspace {
        replacement: char,
        add_prefix_space: bool,
        split: bool,
    },
    Whitespace,
    None,
}

/// Единый токенизатор по HuggingFace `tokenizer.json` с автодетектом `Unigram` / `BPE`.
pub enum TextTokenizer {
    Unigram(UnigramTokenizer),
    Bpe(Box<BpeTokenizer>),
}

impl TextTokenizer {
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|err| format!("Ошибка чтения tokenizer.json {}: {err}", path.display()))?;
        Self::from_json_str(&raw)
    }

    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let header: TokenizerHeader =
            serde_json::from_str(raw).map_err(|err| format!("Ошибка JSON токенизатора: {err}"))?;
        match header.model.model_type.as_str() {
            "Unigram" => UnigramTokenizer::from_json_str(raw).map(Self::Unigram),
            "BPE" => BpeTokenizer::from_json_str(raw)
                .map(Box::new)
                .map(Self::Bpe),
            other => Err(format!("Неподдерживаемый тип токенизатора: {other}")),
        }
    }

    pub fn pad_id(&self) -> i64 {
        match self {
            Self::Unigram(u) => u.pad_id(),
            Self::Bpe(b) => b.pad_id(),
        }
    }

    pub fn vocab_size(&self) -> usize {
        match self {
            Self::Unigram(u) => u.vocab_size(),
            Self::Bpe(b) => b.vocab_size(),
        }
    }

    pub fn is_bpe(&self) -> bool {
        matches!(self, Self::Bpe(_))
    }

    pub fn encode_single(&self, text: &str, max_len: usize) -> Vec<i64> {
        match self {
            Self::Unigram(u) => u.encode_single(text, max_len),
            Self::Bpe(b) => b.encode_single(text, max_len),
        }
    }

    pub fn encode_text(&self, text: &str) -> Vec<i64> {
        match self {
            Self::Unigram(u) => u.encode_text(text),
            Self::Bpe(b) => b.encode_text(text),
        }
    }
}

/// Токенизатор BPE из HuggingFace `tokenizer.json` (ByteLevel / Metaspace).
pub struct BpeTokenizer {
    piece_to_sym: HashMap<String, u32>,
    sym_to_vocab: Vec<Option<i64>>,
    merges: HashMap<(u32, u32), (usize, u32)>,
    byte_to_char: [char; 256],
    bos_id: Option<i64>,
    eos_id: Option<i64>,
    pad_id: i64,
    unk_id: i64,
    vocab_size: usize,
    use_nfkc: bool,
    lowercase: bool,
    pre_tokenizer: PreTokenizerKind,
    continuing_prefix: String,
    end_suffix: String,
    fuse_unk: bool,
    byte_fallback: bool,
}

impl BpeTokenizer {
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let parsed: BpeTokenizerJson =
            serde_json::from_str(raw).map_err(|err| format!("Ошибка JSON токенизатора: {err}"))?;
        if parsed.model.model_type != "BPE" {
            return Err(format!(
                "Неподдерживаемый тип токенизатора: {}",
                parsed.model.model_type
            ));
        }
        if parsed.model.vocab.is_empty() {
            return Err("Пустой словарь BPE".to_string());
        }

        let mut added_by_content: HashMap<String, i64> = HashMap::new();
        let mut special_ids: HashSet<i64> = HashSet::new();
        let mut max_id: i64 = 0;
        for t in &parsed.added_tokens {
            added_by_content.insert(t.content.clone(), t.id);
            if t.special {
                special_ids.insert(t.id);
            }
            max_id = max_id.max(t.id);
        }
        for &id in parsed.model.vocab.values() {
            max_id = max_id.max(id);
        }
        let vocab_size = parsed
            .model
            .vocab
            .len()
            .max(usize::try_from(max_id.saturating_add(1)).unwrap_or(0));

        let find_tok = |name: &str| -> Option<i64> {
            added_by_content
                .get(name)
                .copied()
                .or_else(|| parsed.model.vocab.get(name).copied())
        };

        let (post_bos, post_eos) = extract_post_specials(parsed.post_processor.as_ref(), &find_tok);
        let (bos_id, eos_id) = if parsed.post_processor.is_some() {
            (post_bos, post_eos)
        } else {
            (
                find_tok("<s>")
                    .or_else(|| find_tok("[CLS]"))
                    .or_else(|| find_tok("<bos>")),
                find_tok("</s>")
                    .or_else(|| find_tok("[SEP]"))
                    .or_else(|| find_tok("<eos>")),
            )
        };
        let pad_id = find_tok("<pad>").or_else(|| find_tok("[PAD]")).unwrap_or(0);
        let unk_id = parsed
            .model
            .unk_token
            .as_deref()
            .and_then(find_tok)
            .or_else(|| find_tok("<unk>"))
            .or_else(|| find_tok("[UNK]"))
            .unwrap_or(3);

        let mut piece_to_sym: HashMap<String, u32> =
            HashMap::with_capacity(parsed.model.vocab.len());
        let mut sym_to_vocab: Vec<Option<i64>> = Vec::with_capacity(parsed.model.vocab.len());
        for (piece, &id) in &parsed.model.vocab {
            if piece.is_empty() || special_ids.contains(&id) {
                continue;
            }
            let sym = u32::try_from(sym_to_vocab.len())
                .map_err(|_| "Словарь BPE превысил лимит u32".to_string())?;
            piece_to_sym.insert(piece.clone(), sym);
            sym_to_vocab.push(Some(id));
        }

        let mut merges: HashMap<(u32, u32), (usize, u32)> =
            HashMap::with_capacity(parsed.model.merges.len());
        for (rank, entry) in parsed.model.merges.iter().enumerate() {
            let Some((a, b)) = merge_pair_strs(entry) else {
                continue;
            };
            let sym_a = intern_symbol(&mut piece_to_sym, &mut sym_to_vocab, a);
            let sym_b = intern_symbol(&mut piece_to_sym, &mut sym_to_vocab, b);
            let merged = format!("{a}{b}");
            let sym_ab = intern_symbol(&mut piece_to_sym, &mut sym_to_vocab, &merged);
            merges.entry((sym_a, sym_b)).or_insert((rank, sym_ab));
        }

        let (_, byte_to_char) = gpt2_byte_tables();
        let use_nfkc = has_nfkc_normalizer(parsed.normalizer.as_ref());
        let lowercase = has_lowercase_normalizer(parsed.normalizer.as_ref());
        let pre_tokenizer = extract_bpe_pretokenizer(parsed.pre_tokenizer.as_ref());

        Ok(Self {
            piece_to_sym,
            sym_to_vocab,
            merges,
            byte_to_char,
            bos_id,
            eos_id,
            pad_id,
            unk_id,
            vocab_size,
            use_nfkc,
            lowercase,
            pre_tokenizer,
            continuing_prefix: parsed.model.continuing_subword_prefix.unwrap_or_default(),
            end_suffix: parsed.model.end_of_word_suffix.unwrap_or_default(),
            fuse_unk: parsed.model.fuse_unk,
            byte_fallback: parsed.model.byte_fallback,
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
        let extra = usize::from(self.bos_id.is_some()) + usize::from(self.eos_id.is_some());
        let take = ids.len().min(max_len.saturating_sub(extra));
        let mut out = Vec::with_capacity(take + extra);
        if let Some(bos) = self.bos_id {
            if out.len() < max_len {
                out.push(bos);
            }
        }
        let room = max_len.saturating_sub(out.len() + usize::from(self.eos_id.is_some()));
        out.extend_from_slice(&ids[..take.min(room)]);
        if let Some(eos) = self.eos_id {
            if out.len() < max_len {
                out.push(eos);
            }
        }
        out
    }

    pub fn encode_text(&self, text: &str) -> Vec<i64> {
        if text.is_empty() {
            return Vec::new();
        }
        let mut normalized = if self.use_nfkc {
            text.nfkc().collect::<String>()
        } else {
            text.to_string()
        };
        if self.lowercase {
            normalized = normalized.to_lowercase();
        }
        if normalized.is_empty() {
            return Vec::new();
        }

        let mut out = Vec::new();
        match self.pre_tokenizer {
            PreTokenizerKind::ByteLevel {
                add_prefix_space,
                use_regex,
            } => {
                let owned;
                let source = if add_prefix_space && !normalized.starts_with(' ') {
                    owned = format!(" {normalized}");
                    owned.as_str()
                } else {
                    normalized.as_str()
                };
                if use_regex {
                    for chunk in gpt2_pretokenize(source) {
                        self.encode_byte_level_chunk(chunk, &mut out);
                    }
                } else {
                    self.encode_byte_level_chunk(source, &mut out);
                }
            }
            PreTokenizerKind::Metaspace {
                replacement,
                add_prefix_space,
                split,
            } => {
                let rep = replacement.to_string();
                let mut replaced = normalized.replace(' ', &rep);
                if add_prefix_space && !replaced.is_empty() && !replaced.starts_with(replacement) {
                    replaced.insert(0, replacement);
                }
                if split {
                    let mut start = 0usize;
                    for (idx, ch) in replaced.char_indices() {
                        if idx > 0 && ch == replacement {
                            self.encode_raw_chunk(&replaced[start..idx], &mut out);
                            start = idx;
                        }
                    }
                    if start < replaced.len() {
                        self.encode_raw_chunk(&replaced[start..], &mut out);
                    }
                } else {
                    self.encode_raw_chunk(&replaced, &mut out);
                }
            }
            PreTokenizerKind::Whitespace => {
                for word in normalized.split_whitespace() {
                    self.encode_raw_chunk(word, &mut out);
                }
            }
            PreTokenizerKind::None => {
                self.encode_raw_chunk(&normalized, &mut out);
            }
        }
        out
    }

    fn encode_byte_level_chunk(&self, chunk: &str, out: &mut Vec<i64>) {
        if chunk.is_empty() {
            return;
        }
        let bytes = chunk.as_bytes();
        let mut word = Vec::with_capacity(bytes.len());
        let mut buf = [0u8; 4];
        for (i, &b) in bytes.iter().enumerate() {
            let mapped = self.byte_to_char[b as usize];
            let s = mapped.encode_utf8(&mut buf);
            let sym = if (!self.continuing_prefix.is_empty() && i > 0)
                || (!self.end_suffix.is_empty() && i + 1 == bytes.len())
            {
                let mut decorated = String::new();
                if !self.continuing_prefix.is_empty() && i > 0 {
                    decorated.push_str(&self.continuing_prefix);
                }
                decorated.push_str(s);
                if !self.end_suffix.is_empty() && i + 1 == bytes.len() {
                    decorated.push_str(&self.end_suffix);
                }
                self.piece_to_sym.get(&decorated).copied()
            } else {
                self.piece_to_sym.get(s).copied()
            };
            word.push(sym.unwrap_or(UNMAPPED_SYM));
        }
        self.apply_bpe_merges(word, out);
    }

    fn encode_raw_chunk(&self, chunk: &str, out: &mut Vec<i64>) {
        if chunk.is_empty() {
            return;
        }
        let total = chunk.chars().count();
        let mut word = Vec::with_capacity(total);
        let mut buf = [0u8; 4];
        for (i, ch) in chunk.chars().enumerate() {
            let s = ch.encode_utf8(&mut buf);
            let sym = if (!self.continuing_prefix.is_empty() && i > 0)
                || (!self.end_suffix.is_empty() && i + 1 == total)
            {
                let mut decorated = String::new();
                if !self.continuing_prefix.is_empty() && i > 0 {
                    decorated.push_str(&self.continuing_prefix);
                }
                decorated.push_str(s);
                if !self.end_suffix.is_empty() && i + 1 == total {
                    decorated.push_str(&self.end_suffix);
                }
                self.piece_to_sym.get(&decorated).copied()
            } else {
                self.piece_to_sym.get(s).copied()
            };
            if let Some(found) = sym {
                word.push(found);
            } else if self.byte_fallback {
                for &b in s.as_bytes() {
                    let fb = format!("<0x{b:02X}>");
                    word.push(self.piece_to_sym.get(&fb).copied().unwrap_or(UNMAPPED_SYM));
                }
            } else {
                word.push(UNMAPPED_SYM);
            }
        }
        self.apply_bpe_merges(word, out);
    }

    fn apply_bpe_merges(&self, mut word: Vec<u32>, out: &mut Vec<i64>) {
        if word.len() > 1 && !self.merges.is_empty() {
            loop {
                let mut best_rank = usize::MAX;
                let mut best_pair = (UNMAPPED_SYM, UNMAPPED_SYM);
                let mut best_merged = UNMAPPED_SYM;
                for pair in word.windows(2) {
                    if pair[0] == UNMAPPED_SYM || pair[1] == UNMAPPED_SYM {
                        continue;
                    }
                    if let Some(&(rank, merged)) = self.merges.get(&(pair[0], pair[1])) {
                        if rank < best_rank {
                            best_rank = rank;
                            best_pair = (pair[0], pair[1]);
                            best_merged = merged;
                        }
                    }
                }
                if best_rank == usize::MAX {
                    break;
                }
                let mut next = Vec::with_capacity(word.len());
                let mut idx = 0usize;
                while idx < word.len() {
                    if idx + 1 < word.len()
                        && word[idx] == best_pair.0
                        && word[idx + 1] == best_pair.1
                    {
                        next.push(best_merged);
                        idx += 2;
                    } else {
                        next.push(word[idx]);
                        idx += 1;
                    }
                }
                word = next;
                if word.len() < 2 {
                    break;
                }
            }
        }

        let mut prev_unk = false;
        for sym in word {
            let vocab_id = if sym == UNMAPPED_SYM {
                None
            } else {
                self.sym_to_vocab.get(sym as usize).and_then(|id| *id)
            };
            match vocab_id {
                Some(id) => {
                    prev_unk = false;
                    out.push(id);
                }
                None => {
                    if self.fuse_unk && prev_unk {
                        continue;
                    }
                    prev_unk = true;
                    out.push(self.unk_id);
                }
            }
        }
    }
}

fn merge_pair_strs(entry: &MergeEntry) -> Option<(&str, &str)> {
    match entry {
        MergeEntry::Str(s) => s.split_once(' '),
        MergeEntry::Pair(a, b) => Some((a.as_str(), b.as_str())),
    }
}

fn intern_symbol(
    piece_to_sym: &mut HashMap<String, u32>,
    sym_to_vocab: &mut Vec<Option<i64>>,
    piece: &str,
) -> u32 {
    if let Some(&sym) = piece_to_sym.get(piece) {
        return sym;
    }
    let sym = u32::try_from(sym_to_vocab.len()).unwrap_or(UNMAPPED_SYM - 1);
    piece_to_sym.insert(piece.to_string(), sym);
    sym_to_vocab.push(None);
    sym
}

fn has_nfkc_normalizer(val: Option<&serde_json::Value>) -> bool {
    let Some(node) = val else {
        return false;
    };
    if matches!(
        node.get("type").and_then(|v| v.as_str()),
        Some("NFKC" | "Precompiled")
    ) {
        return true;
    }
    node.get("normalizers")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| arr.iter().any(|item| has_nfkc_normalizer(Some(item))))
}

fn extract_bpe_pretokenizer(val: Option<&serde_json::Value>) -> PreTokenizerKind {
    let Some(node) = val else {
        return PreTokenizerKind::None;
    };
    if let Some(bl) = find_pretokenizer_node(node, "ByteLevel") {
        let add_prefix_space = bl
            .get("add_prefix_space")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let use_regex = bl
            .get("use_regex")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        return PreTokenizerKind::ByteLevel {
            add_prefix_space,
            use_regex,
        };
    }
    if find_pretokenizer_node(node, "Metaspace").is_some() {
        let (replacement, add_prefix_space, split) = extract_metaspace(Some(node));
        return PreTokenizerKind::Metaspace {
            replacement,
            add_prefix_space,
            split,
        };
    }
    if find_pretokenizer_node(node, "Whitespace").is_some()
        || find_pretokenizer_node(node, "WhitespaceSplit").is_some()
    {
        return PreTokenizerKind::Whitespace;
    }
    PreTokenizerKind::None
}

fn extract_post_specials(
    val: Option<&serde_json::Value>,
    find_tok: &dyn Fn(&str) -> Option<i64>,
) -> (Option<i64>, Option<i64>) {
    let Some(node) = val else {
        return (None, None);
    };
    let kind = node.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match kind {
        "RobertaProcessing" | "BertProcessing" => {
            let bos = extract_pair_token_id(node.get("cls"), find_tok);
            let eos = extract_pair_token_id(node.get("sep"), find_tok);
            (bos, eos)
        }
        "TemplateProcessing" => {
            let specials = node.get("special_tokens");
            let single = node.get("single").and_then(|v| v.as_array());
            let mut bos = None;
            let mut eos = None;
            if let Some(seq) = single {
                if let Some(first) = seq.first() {
                    bos = resolve_template_special(first, specials, find_tok);
                }
                if let Some(last) = seq.last() {
                    eos = resolve_template_special(last, specials, find_tok);
                }
            }
            (bos, eos)
        }
        "Sequence" => {
            let Some(items) = node.get("processors").and_then(|v| v.as_array()) else {
                return (None, None);
            };
            for item in items {
                let (b, e) = extract_post_specials(Some(item), find_tok);
                if b.is_some() || e.is_some() {
                    return (b, e);
                }
            }
            (None, None)
        }
        _ => (None, None),
    }
}

fn extract_pair_token_id(
    val: Option<&serde_json::Value>,
    find_tok: &dyn Fn(&str) -> Option<i64>,
) -> Option<i64> {
    let arr = val?.as_array()?;
    arr.get(1)
        .and_then(|v| v.as_i64())
        .or_else(|| arr.first().and_then(|v| v.as_str()).and_then(find_tok))
}

fn resolve_template_special(
    item: &serde_json::Value,
    specials: Option<&serde_json::Value>,
    find_tok: &dyn Fn(&str) -> Option<i64>,
) -> Option<i64> {
    let id_key = item
        .get("SpecialToken")
        .and_then(|st| st.get("id"))
        .and_then(|v| v.as_str())?;
    specials
        .and_then(|map| map.get(id_key))
        .and_then(|entry| entry.get("ids"))
        .and_then(|ids| ids.as_array())
        .and_then(|arr| arr.first())
        .and_then(|v| v.as_i64())
        .or_else(|| find_tok(id_key))
}

#[cfg(test)]
mod tests {
    use super::TextTokenizer;

    fn sample_bpe_byte_level_json() -> &'static str {
        r#"{
            "added_tokens": [
                {"id": 0, "content": "<pad>", "special": true},
                {"id": 1, "content": "<s>", "special": true},
                {"id": 2, "content": "</s>", "special": true},
                {"id": 3, "content": "<unk>", "special": true}
            ],
            "normalizer": null,
            "pre_tokenizer": {
                "type": "ByteLevel",
                "add_prefix_space": false,
                "use_regex": true
            },
            "post_processor": {
                "type": "RobertaProcessing",
                "sep": ["</s>", 2],
                "cls": ["<s>", 1]
            },
            "model": {
                "type": "BPE",
                "vocab": {
                    "<pad>": 0,
                    "<s>": 1,
                    "</s>": 2,
                    "<unk>": 3,
                    "s": 4,
                    "e": 5,
                    "a": 6,
                    "r": 7,
                    "c": 8,
                    "h": 9,
                    "_": 10,
                    ":": 11,
                    "Ġ": 12,
                    "Ð": 13,
                    "¿": 14,
                    "Ģ": 15,
                    "¸": 16,
                    "²": 17,
                    "µ": 18,
                    "Ñ": 19,
                    "Ĥ": 20,
                    "se": 21,
                    "ar": 22,
                    "ch": 23,
                    "search": 24,
                    "Ð¿": 25,
                    "ÑĢ": 26,
                    "Ð¸": 27,
                    "Ð²": 28,
                    "Ðµ": 29,
                    "ÑĤ": 30,
                    "ĠÐ¿": 31,
                    "ĠÐ¿ÑĢ": 32,
                    "Ð¸Ð²": 33,
                    "ÐµÑĤ": 34,
                    "ĠÐ¿ÑĢÐ¸Ð²": 35,
                    "ĠÐ¿ÑĢÐ¸Ð²ÐµÑĤ": 36
                },
                "merges": [
                    "s e",
                    "a r",
                    "c h",
                    "se ar",
                    "sear ch",
                    "Ð ¿",
                    "Ñ Ģ",
                    "Ð ¸",
                    "Ð ²",
                    "Ð µ",
                    "Ñ Ĥ",
                    "Ġ Ð¿",
                    "ĠÐ¿ ÑĢ",
                    "Ð¸ Ð²",
                    "Ðµ ÑĤ",
                    ["ĠÐ¿ÑĢ", "Ð¸Ð²"],
                    ["ĠÐ¿ÑĢÐ¸Ð²", "ÐµÑĤ"]
                ]
            }
        }"#
    }

    #[test]
    fn autodetects_bpe_byte_level_and_applies_roberta_specials() {
        let tok = TextTokenizer::from_json_str(sample_bpe_byte_level_json()).unwrap();
        assert!(tok.is_bpe());
        assert_eq!(tok.pad_id(), 0);
        assert_eq!(tok.vocab_size(), 37);

        let ids = tok.encode_single("search_ привет", 512);
        assert_eq!(ids, vec![1, 24, 10, 36, 2]);
    }

    #[test]
    fn bpe_truncates_and_blocks_special_literal_in_text() {
        let tok = TextTokenizer::from_json_str(sample_bpe_byte_level_json()).unwrap();
        let long = "search ".repeat(10);
        let ids = tok.encode_single(&long, 5);
        assert_eq!(ids.len(), 5);
        assert_eq!(ids[0], 1);
        assert_eq!(ids[4], 2);

        let lit = tok.encode_text("</s>");
        assert!(!lit.contains(&2));
    }

    #[test]
    fn bpe_supports_metaspace_and_byte_fallback() {
        let raw = r#"{
            "added_tokens": [
                {"id": 0, "content": "<pad>", "special": true},
                {"id": 1, "content": "<s>", "special": true},
                {"id": 2, "content": "</s>", "special": true},
                {"id": 3, "content": "<unk>", "special": true}
            ],
            "pre_tokenizer": {
                "type": "Metaspace",
                "replacement": "▁",
                "prepend_scheme": "always",
                "split": true
            },
            "model": {
                "type": "BPE",
                "byte_fallback": true,
                "vocab": {
                    "<pad>": 0,
                    "<s>": 1,
                    "</s>": 2,
                    "<unk>": 3,
                    "▁": 4,
                    "т": 5,
                    "е": 6,
                    "с": 7,
                    "▁т": 8,
                    "ес": 9,
                    "▁тес": 10,
                    "<0x7A>": 11
                },
                "merges": [
                    "▁ т",
                    "е с",
                    "▁т ес"
                ]
            }
        }"#;
        let tok = TextTokenizer::from_json_str(raw).unwrap();
        assert!(tok.is_bpe());
        assert_eq!(tok.encode_single("тес z", 32), vec![1, 10, 4, 11, 2]);
    }

    #[test]
    fn autodetects_unigram_model() {
        let raw = r#"{
            "added_tokens": [
                {"id": 0, "content": "<s>", "special": true},
                {"id": 1, "content": "<pad>", "special": true},
                {"id": 2, "content": "</s>", "special": true},
                {"id": 3, "content": "<unk>", "special": true}
            ],
            "model": {
                "type": "Unigram",
                "unk_id": 3,
                "vocab": [["<s>", 0.0], ["<pad>", 0.0], ["</s>", 0.0], ["<unk>", 0.0], ["▁тест", -1.0]]
            }
        }"#;
        let tok = TextTokenizer::from_json_str(raw).unwrap();
        assert!(!tok.is_bpe());
        assert_eq!(tok.pad_id(), 1);
        assert_eq!(tok.vocab_size(), 5);
        assert_eq!(tok.encode_single("тест", 16), vec![0, 4, 2]);
    }
}
