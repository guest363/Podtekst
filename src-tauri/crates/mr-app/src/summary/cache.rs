use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use mr_summarize::artifact::Warning;
use mr_summarize::{
    classify, preset, structured::ReconciledPlan, text, Classification, Detail, Transcript,
};

use super::store::{Paths, StoreError};

#[derive(Clone)]
pub struct Source {
    pub transcript: Transcript,
    pub rev: String,
    pub short: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedReconciled {
    pub plan: ReconciledPlan,
    pub warnings: Vec<Warning>,
    pub parser_recovered: usize,
    pub injection_flagged: usize,
}

struct BoundedCache<K, V> {
    cap: usize,
    map: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K: Eq + Hash + Clone, V: Clone> BoundedCache<K, V> {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&self, key: &K) -> Option<V> {
        self.map.get(key).cloned()
    }

    fn insert(&mut self, key: K, value: V) {
        if self.map.contains_key(&key) {
            self.order.retain(|k| k != &key);
        }
        self.map.insert(key.clone(), value);
        self.order.push_back(key);
        while self.order.len() > self.cap {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
    }
}

type SourceKey = String;

fn source_cache() -> &'static Mutex<BoundedCache<SourceKey, Source>> {
    static CACHE: OnceLock<Mutex<BoundedCache<SourceKey, Source>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BoundedCache::new(8)))
}

/// Ключ `(path,len,mtime)`: правка расшифровки меняет mtime и промахивается.
fn source_key(paths: &Paths) -> SourceKey {
    let meta = std::fs::metadata(&paths.transcript).ok();
    let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let mtime = meta
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}|{len}|{mtime}", paths.transcript.display())
}

pub fn read(paths: &Paths) -> Result<Source, StoreError> {
    let key = source_key(paths);
    if let Some(hit) = source_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
    {
        return Ok(hit);
    }
    let text = std::fs::read_to_string(&paths.transcript).map_err(|_| StoreError::NoTranscript)?;
    let transcript = Transcript::from_json(&text).map_err(|_| StoreError::NoText)?;
    let check = match classify::validate_source(&transcript) {
        Ok(check) => check,
        Err(mr_summarize::SummaryError::TooShort { .. }) => return Err(StoreError::TooShort),
        Err(_) => return Err(StoreError::NoText),
    };
    let rev = mr_summarize::artifact::source_rev(&transcript.utterances);
    let source = Source {
        transcript,
        rev,
        short: check.short,
    };
    source_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, source.clone());
    Ok(source)
}

type ClassKey = (String, u32, String);

fn class_cache() -> &'static Mutex<BoundedCache<ClassKey, Classification>> {
    static CACHE: OnceLock<Mutex<BoundedCache<ClassKey, Classification>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BoundedCache::new(64)))
}

/// LRU 64 по `(source_rev, heuristic_version, spec_version)`; не персистится.
pub fn classify_cached(source: &Source) -> (Classification, bool) {
    let key = (
        source.rev.clone(),
        classify::HEURISTIC_VERSION,
        classify::SPEC_VERSION.to_string(),
    );
    if let Some(hit) = class_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
    {
        return (hit, true);
    }
    let result = classify::classify(&source.transcript);
    class_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, result.clone());
    (result, false)
}

type ReconciledKey = String;

fn reconciled_cache() -> &'static Mutex<BoundedCache<ReconciledKey, CachedReconciled>> {
    static CACHE: OnceLock<Mutex<BoundedCache<ReconciledKey, CachedReconciled>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BoundedCache::new(16)))
}

pub fn reconciled_key(
    respelled_rev: &str,
    preset: &preset::Preset,
    detail: Detail,
    output_language: text::Language,
    model_sha: &str,
    n_ctx: u32,
) -> ReconciledKey {
    let sections: Vec<&str> = preset.sections.iter().map(|s| s.id.as_ref()).collect();
    format!(
        "{respelled_rev}|{}|{}|{}|{}|{:?}|{}|{model_sha}|{n_ctx}|{}",
        preset.id,
        preset.prompt_version,
        preset.ignore_chatter,
        preset.protocol_mode == preset::ProtocolMode::Strict,
        detail,
        output_language.as_str(),
        sections.join(",")
    )
}

pub fn get_reconciled(key: &str) -> Option<CachedReconciled> {
    reconciled_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key.to_owned())
}

pub fn put_reconciled(key: ReconciledKey, entry: CachedReconciled) {
    reconciled_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, entry);
}

#[cfg(test)]
mod tests {
    use super::*;
    use mr_summarize::Utterance;

    #[test]
    fn classification_key_includes_revision() {
        let source = Source {
            transcript: Transcript {
                utterances: vec![Utterance {
                    start: 0.0,
                    end: 1.0,
                    speaker: "S".into(),
                    text: "Обсудили срок запуска.".into(),
                }],
            },
            rev: "rev-a".into(),
            short: true,
        };
        let (a, hit) = classify_cached(&source);
        assert!(!hit);
        let (_, hit) = classify_cached(&source);
        assert!(hit);
        let other = Source {
            rev: "rev-b".into(),
            ..source
        };
        let (b, hit) = classify_cached(&other);
        assert!(!hit);
        assert_eq!(a.preset_id, b.preset_id);
    }

    #[test]
    fn reconciled_cache_hits_and_isolates_key() {
        let meeting = preset::get("meeting").unwrap();
        let k1 = reconciled_key(
            "rev-r1",
            meeting,
            Detail::Normal,
            text::Language::Ru,
            "sha",
            16_384,
        );
        let k2 = reconciled_key(
            "rev-r1",
            meeting,
            Detail::Long,
            text::Language::Ru,
            "sha",
            16_384,
        );
        assert_ne!(k1, k2);
        assert!(get_reconciled(&k1).is_none());
        let entry = CachedReconciled {
            plan: ReconciledPlan {
                events: Vec::new(),
                cancelled: Vec::new(),
                by_id: HashMap::new(),
            },
            warnings: vec![Warning::CoverageLow],
            parser_recovered: 1,
            injection_flagged: 0,
        };
        put_reconciled(k1.clone(), entry.clone());
        assert_eq!(get_reconciled(&k1), Some(entry));
        assert!(get_reconciled(&k2).is_none());
    }
}
