use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum MlError {
    #[error("пустой вектор")]
    EmptyVector,
    #[error("размерности не совпадают: {0} vs {1}")]
    DimMismatch(usize, usize),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, MlError>;

pub mod cluster;
pub mod dictionary;
pub mod hotwords;

pub const EMBEDDING_SPACE: &str = "eres2netv2-192-v1";
pub const EMBEDDING_DIM: usize = 192;

/// Порог сходства «это тот же голос» для ERes2NetV2. Калибровка на официальных
/// примерах 3D-Speaker и реальных встречах: разные дикторы ≤ 0.22, один голос ≥ 0.48
/// (фрагменты от 1.5 с); у самой модели в карточке порог 0.365.
pub const DEFAULT_MATCH_THRESHOLD: f64 = 0.45;
/// Калибровка на живом кейсе: лучший 0.585, второй 0.566 (margin 0.019) — оба
/// выше порога, и при 0.03 голос ошибочно оставался без имени. 0.015 сохраняет
/// отсечку для совсем близких кандидатов.
pub const DEFAULT_MIN_MARGIN: f64 = 0.015;
// shortcut: 1.8/0.04 — стартовые значения без размеченного набора; перекалибровать на реальных ложных срабатываниях.
const MIN_COHORT_Z: f64 = 1.8;
const MIN_COHORT_SIGMA: f64 = 0.04;
const COHORT_TOP_K: usize = 5;
/// shortcut: 0.015 — эмпирический пол по живому кейсу margin 0.019; перепроверить
/// на размеченном наборе при смене модели.
const MIN_MATCH_MARGIN_FLOOR: f64 = 0.015;
/// Без второго профиля margin и cohort z-score не работают: на замере
/// AMI/VoxConverse/Golos/FLEURS (29 дикторов + 80 дистракторов) порог 0.55
/// снижает FAR с 2.99% до 0.51% при FRR=0.0% на кластерах (от 2 реплик).
pub const SINGLE_PROFILE_THRESHOLD: f64 = 0.55;
/// Профиль с единственным прототипом без внутрипрофильного разброса чаще ложно матчится в группе.
pub const SINGLE_PROTOTYPE_THRESHOLD: f64 = 0.55;
/// Порог сходства, ниже которого резкий разрыв F0 блокирует ложное совпадение чужого регистра.
pub const F0_MISMATCH_MAX_SIM: f64 = 0.65;
pub const F0_MISMATCH_SEMITONES: f64 = 6.0;
/// При 2–3 профилях cohort z-score ещё выключен (включается с 4): порог 0.50
/// снижает FAR вдвое (4.82%→2.30% и 7.96%→3.78%) при FRR=0.0% на кластерах.
const SMALL_COHORT_THRESHOLD: f64 = 0.50;
pub const HIGH_CONFIDENCE_THRESHOLD: f64 = 0.78;
pub const SAME_SPEAKER_MERGE_SIM: f64 = 0.55;
pub const MAX_PROTOTYPES: usize = 10;

/// Один сильный прототип не должен тонуть в среднем: на живом кейсе top=0.997,
/// centroid=0.741, из-за чего короткий кластер не проходил порог 0.95.
/// Fallback включается только при почти точном top-1 и большом разрыве с
/// средним — иначе поведение остаётся прежним.
const TOP_PROTOTYPE_MIN_SIM: f64 = 0.90;
const TOP_PROTOTYPE_GAP: f64 = 0.15;
const TOP_PROTOTYPE_PENALTY: f64 = 0.02;
/// Совсем короткий образец может дать случайный всплеск сходства.
const TOP_PROTOTYPE_MIN_QUALITY: f64 = 1.0;

/// Нормализация меток времени в канонический формат RFC3339 (P1, P9).
///
/// Десериализатор `updated_at`: принимает числовые epoch-секунды (нормализует в
/// строку RFC3339) и готовые строки RFC3339 (пропускает как есть).
fn normalize_timestamp_rfc3339(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(secs) = trimmed.parse::<i64>() {
        if let Some(dt) = chrono::DateTime::from_timestamp(secs, 0) {
            return dt.to_rfc3339();
        }
    }
    trimmed.to_string()
}

fn deserialize_as_string<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct StringOrNumberVisitor;

    impl<'de> serde::de::Visitor<'de> for StringOrNumberVisitor {
        type Value = String;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("an RFC3339 timestamp string or epoch number")
        }

        fn visit_str<E>(self, v: &str) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(normalize_timestamp_rfc3339(v))
        }

        fn visit_string<E>(self, v: String) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(normalize_timestamp_rfc3339(&v))
        }

        fn visit_u64<E>(self, v: u64) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            let s = chrono::DateTime::from_timestamp(v as i64, 0)
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_else(|| v.to_string());
            Ok(s)
        }

        fn visit_i64<E>(self, v: i64) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            let s = chrono::DateTime::from_timestamp(v, 0)
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_else(|| v.to_string());
            Ok(s)
        }

        fn visit_f64<E>(self, v: f64) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            let s = chrono::DateTime::from_timestamp(v as i64, 0)
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_else(|| (v as u64).to_string());
            Ok(s)
        }
    }

    deserializer.deserialize_any(StringOrNumberVisitor)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Prototype {
    pub id: String,
    pub embedding: Vec<f64>,
    #[serde(default = "default_dur")]
    pub duration_sec: f64,
    #[serde(default = "default_qual")]
    pub quality: f64,
    #[serde(default, deserialize_with = "deserialize_as_string")]
    pub created_at: String,
    pub snippet_relpath: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub f0_median_hz: Option<f64>,
}

fn default_dur() -> f64 {
    4.0
}
fn default_qual() -> f64 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeakerProfile {
    pub name: String,
    #[serde(default)]
    pub pack_id: String,
    #[serde(default)]
    pub pack_name: String,
    #[serde(default)]
    pub embedding: Vec<f64>,
    #[serde(default)]
    pub samples_count: u32,
    #[serde(default, deserialize_with = "deserialize_as_string")]
    pub updated_at: String,
    #[serde(default)]
    pub prototypes: Vec<Prototype>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub f0_median_hz: Option<f64>,
}

/// Профиль с одним прототипом требует повышенный порог сходства.
pub fn is_single_sample_profile(profile: &SpeakerProfile) -> bool {
    profile.prototypes.len() == 1
}

/// Разрыв F0 более чем на пол-октавы при умеренном сходстве отсекает чужой голосовой регистр.
pub fn f0_incompatible(cluster_f0: Option<f64>, profile_f0: Option<f64>, similarity: f64) -> bool {
    let (Some(cf), Some(pf)) = (cluster_f0, profile_f0) else {
        return false;
    };
    if !cf.is_finite() || !pf.is_finite() || cf <= 1.0 || pf <= 1.0 {
        return false;
    }
    if similarity >= F0_MISMATCH_MAX_SIM {
        return false;
    }
    let semitones = (12.0 * (cf / pf).log2()).abs();
    semitones > F0_MISMATCH_SEMITONES
}

/// Агрегирует валидные значения F0 прототипов в медиану с точностью 0.1 Гц.
pub fn median_f0_hz(values: impl IntoIterator<Item = Option<f64>>) -> Option<f64> {
    let mut vals: Vec<f64> = values
        .into_iter()
        .flatten()
        .filter(|v| v.is_finite() && *v > 1.0)
        .collect();
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(f64::total_cmp);
    let mid = vals.len() / 2;
    let raw = if vals.len() % 2 == 1 {
        vals[mid]
    } else {
        (vals[mid - 1] + vals[mid]) * 0.5
    };
    Some((raw * 10.0).round() / 10.0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchCandidate {
    pub name: String,
    #[serde(default)]
    pub pack_id: String,
    #[serde(default)]
    pub pack_name: String,
    pub similarity: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterMatch {
    pub matched: bool,
    pub name: Option<String>,
    #[serde(default)]
    pub pack_id: Option<String>,
    #[serde(default)]
    pub pack_name: Option<String>,
    pub similarity: f64,
    pub margin: f64,
    #[serde(default)]
    pub candidates: Vec<MatchCandidate>,
}

pub fn l2_normalize(v: &[f64]) -> Vec<f64> {
    let norm = v.iter().map(|x| x * x).sum::<f64>().sqrt();
    if !norm.is_finite() || norm < 1e-12 {
        return vec![0.0; v.len()];
    }
    v.iter().map(|x| x / norm).collect()
}

pub fn cosine_similarity(a: &[f64], b: &[f64]) -> f64 {
    if a.is_empty() || b.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let dot: f64 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let na = a.iter().map(|x| x * x).sum::<f64>().sqrt();
    let nb = b.iter().map(|x| x * x).sum::<f64>().sqrt();
    if !dot.is_finite() || !na.is_finite() || !nb.is_finite() || na < 1e-12 || nb < 1e-12 {
        return 0.0;
    }
    (dot / (na * nb)).clamp(-1.0, 1.0)
}

pub fn interval_gap(a_start: f64, a_end: f64, b_start: f64, b_end: f64) -> f64 {
    (a_start - b_end).max(b_start - a_end).max(0.0)
}

pub fn weighted_centroid(vecs: &[Vec<f64>], weights: &[f64]) -> Vec<f64> {
    if vecs.is_empty() {
        return vec![];
    }
    let dim = vecs[0].len();
    let mut acc = vec![0.0; dim];
    let mut total = 0.0;
    for (v, w) in vecs.iter().zip(weights.iter()) {
        if v.len() != dim || v.iter().any(|x| !x.is_finite()) {
            continue;
        }
        let ww = if w.is_finite() { w.max(1e-6) } else { 1e-6 };
        for (i, val) in v.iter().enumerate() {
            acc[i] += val * ww;
        }
        total += ww;
    }
    if !total.is_finite() || total <= 1e-12 {
        return vecs[0].clone();
    }
    let mean: Vec<f64> = acc.iter().map(|x| x / total).collect();
    l2_normalize(&mean)
}

fn cosine_with_normalized_query(q: &[f64], p: &[f64]) -> f64 {
    if q.is_empty() || p.is_empty() || q.len() != p.len() {
        return 0.0;
    }
    let dot: f64 = q.iter().zip(p.iter()).map(|(x, y)| x * y).sum();
    let np = p.iter().map(|x| x * x).sum::<f64>().sqrt();
    if !dot.is_finite() || !np.is_finite() || np < 1e-12 {
        return 0.0;
    }
    (dot / np).clamp(-1.0, 1.0)
}

fn score_speaker_similarity_normalized(q: &[f64], profile: &SpeakerProfile) -> f64 {
    if q.iter().all(|x| *x == 0.0) {
        return 0.0;
    }
    let mut sims: Vec<(f64, f64)> = profile
        .prototypes
        .iter()
        .filter(|p| p.embedding.len() == q.len())
        .map(|p| {
            let quality = (p.duration_sec.min(6.0) * p.quality).max(0.1);
            (cosine_with_normalized_query(q, &p.embedding), quality)
        })
        .collect();
    let c_sim = if profile.embedding.len() == q.len() {
        cosine_with_normalized_query(q, &profile.embedding)
    } else {
        -1.0
    };
    if sims.is_empty() {
        return c_sim.max(0.0);
    }
    sims.sort_by(|a, b| b.0.total_cmp(&a.0));
    if sims.len() == 1 {
        return sims[0].0.max(c_sim);
    }
    const NOMINAL: [f64; 3] = [0.55, 0.30, 0.15];
    let mut num = 0.0;
    let mut den = 0.0;
    for (i, &(similarity, quality)) in sims.iter().take(3).enumerate() {
        let weight = NOMINAL[i] * quality;
        num += weight * similarity;
        den += weight;
    }
    let weighted = if den > 0.0 { num / den } else { sims[0].0 };
    let base = weighted.max(c_sim);
    let top = sims[0].0;
    if top >= TOP_PROTOTYPE_MIN_SIM
        && top - base >= TOP_PROTOTYPE_GAP
        && sims[0].1 >= TOP_PROTOTYPE_MIN_QUALITY
    {
        return (top - TOP_PROTOTYPE_PENALTY).max(base);
    }
    base
}

pub fn score_speaker_similarity(query: &[f64], profile: &SpeakerProfile) -> f64 {
    let q = l2_normalize(query);
    if q.is_empty() {
        return 0.0;
    }
    score_speaker_similarity_normalized(&q, profile)
}

pub fn best_profile_match<'a>(
    embedding: &[f64],
    profiles: &'a [SpeakerProfile],
) -> Option<(&'a SpeakerProfile, f64, f64)> {
    let q = l2_normalize(embedding);
    let (mut best, mut second) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    let mut best_profile: Option<&'a SpeakerProfile> = None;
    for profile in profiles {
        let score = if q.is_empty() {
            0.0
        } else {
            score_speaker_similarity_normalized(&q, profile)
        };
        if score > best {
            second = best;
            best = score;
            best_profile = Some(profile);
        } else if score > second {
            second = score;
        }
    }
    best_profile.map(|profile| (profile, best, second))
}

pub fn linear_sum_assignment_max(score: &[Vec<f64>]) -> Vec<(usize, usize)> {
    let n_rows = score.len();
    if n_rows == 0 {
        return vec![];
    }
    let n_cols = score[0].len();
    if n_cols == 0 {
        return vec![];
    }
    let (mat, n, m, transposed): (Vec<Vec<f64>>, usize, usize, bool) = if n_rows > n_cols {
        let mut t = vec![vec![0.0; n_rows]; n_cols];
        for r in 0..n_rows {
            for c in 0..n_cols {
                t[c][r] = score[r][c];
            }
        }
        (t, n_cols, n_rows, true)
    } else {
        (score.to_vec(), n_rows, n_cols, false)
    };
    // Нефинитное сходство (inf/nan) превращало cost в NaN: `cur < minv[j]`
    // никогда не срабатывал, и венгерский цикл не находил j1 (зависание).
    let score_of = |x: f64| if x.is_finite() { x.max(0.0) } else { 0.0 };
    let max_val = mat
        .iter()
        .flat_map(|r| r.iter())
        .map(|&x| score_of(x))
        .fold(0.0_f64, f64::max)
        + 1.0;
    let cost: Vec<Vec<f64>> = mat
        .iter()
        .map(|row| row.iter().map(|&x| max_val - score_of(x)).collect())
        .collect();
    let mut u = vec![0.0; n + 1];
    let mut v = vec![0.0; m + 1];
    let mut p = vec![0usize; m + 1];
    let mut way = vec![0usize; m + 1];
    for i in 1..=n {
        p[0] = i;
        let mut j0 = 0usize;
        let mut minv = vec![f64::INFINITY; m + 1];
        let mut used = vec![false; m + 1];
        loop {
            used[j0] = true;
            let i0 = p[j0];
            let mut delta = f64::INFINITY;
            let mut j1 = 0usize;
            for j in 1..=m {
                if !used[j] {
                    let cur = cost[i0 - 1][j - 1] - u[i0] - v[j];
                    if cur < minv[j] {
                        minv[j] = cur;
                        way[j] = j0;
                    }
                    if minv[j] < delta {
                        delta = minv[j];
                        j1 = j;
                    }
                }
            }
            for j in 0..=m {
                if used[j] {
                    u[p[j]] += delta;
                    v[j] -= delta;
                } else {
                    minv[j] -= delta;
                }
            }
            j0 = j1;
            if p[j0] == 0 {
                break;
            }
        }
        loop {
            let j1 = way[j0];
            p[j0] = p[j1];
            j0 = j1;
            if j0 == 0 {
                break;
            }
        }
    }
    let mut pairs = Vec::new();
    for (j, &pj) in p.iter().enumerate().skip(1) {
        if pj > 0 {
            let (r, c) = (pj - 1, j - 1);
            if transposed {
                pairs.push((c, r));
            } else {
                pairs.push((r, c));
            }
        }
    }
    pairs
}

fn cohort_z_score(row: &[f64], candidate: usize, score: f64) -> f64 {
    let mut cohort: Vec<f64> = row
        .iter()
        .enumerate()
        .filter(|&(index, _)| index != candidate)
        .map(|(_, &value)| value)
        .collect();
    if cohort.len() < 2 {
        return f64::INFINITY;
    }
    cohort.sort_by(|a, b| b.total_cmp(a));
    cohort.truncate(COHORT_TOP_K);
    let mean = cohort.iter().sum::<f64>() / cohort.len() as f64;
    let variance = cohort
        .iter()
        .map(|value| (value - mean).powi(2))
        .sum::<f64>()
        / cohort.len() as f64;
    (score - mean) / variance.sqrt().max(MIN_COHORT_SIGMA)
}

fn pair_eligible(
    row: &[f64],
    col: usize,
    profile: &SpeakerProfile,
    cluster_f0: Option<f64>,
    threshold: f64,
    min_margin: f64,
) -> Option<(f64, f64)> {
    let s = row[col];
    let n_profiles = row.len();
    let mut min_sim = match n_profiles {
        1 => threshold.max(SINGLE_PROFILE_THRESHOLD),
        2 | 3 => threshold.max(SMALL_COHORT_THRESHOLD),
        _ => threshold,
    };
    if is_single_sample_profile(profile) {
        min_sim = min_sim.max(SINGLE_PROTOTYPE_THRESHOLD);
    }
    if !s.is_finite() || s < min_sim {
        return None;
    }
    if f0_incompatible(cluster_f0, profile.f0_median_hz, s) {
        return None;
    }
    let other_max = if n_profiles > 1 {
        row.iter()
            .enumerate()
            .filter(|&(idx, _)| idx != col)
            .map(|(_, &val)| val)
            .fold(f64::NEG_INFINITY, f64::max)
    } else {
        0.0
    };
    let margin = s - other_max;
    if n_profiles > 1
        && (margin < MIN_MATCH_MARGIN_FLOOR
            || (margin < min_margin && s < HIGH_CONFIDENCE_THRESHOLD))
    {
        return None;
    }
    if n_profiles >= 4 && cohort_z_score(row, col, s) < MIN_COHORT_Z {
        return None;
    }
    Some((s, margin.max(0.0)))
}

fn apply_cluster_match(slot: &mut ClusterMatch, profile: &SpeakerProfile, sim: f64, margin: f64) {
    slot.matched = true;
    slot.name = Some(profile.name.clone());
    slot.pack_id = (!profile.pack_id.is_empty()).then(|| profile.pack_id.clone());
    slot.pack_name = (!profile.pack_name.is_empty()).then(|| profile.pack_name.clone());
    slot.similarity = (sim * 1000.0).round() / 1000.0;
    slot.margin = (margin.max(0.0) * 1000.0).round() / 1000.0;
}

pub fn match_voiceprints_matrix(
    cluster_embeddings: &[Vec<f64>],
    profiles: &[SpeakerProfile],
    threshold: f64,
    min_margin: f64,
) -> Vec<ClusterMatch> {
    match_voiceprints_matrix_with_f0(cluster_embeddings, &[], profiles, threshold, min_margin)
}

/// Сопоставление кластеров с профилями с учётом медианы F0 спикеров.
pub fn match_voiceprints_matrix_with_f0(
    cluster_embeddings: &[Vec<f64>],
    cluster_f0: &[Option<f64>],
    profiles: &[SpeakerProfile],
    threshold: f64,
    min_margin: f64,
) -> Vec<ClusterMatch> {
    let f0_at = |r: usize| -> Option<f64> { cluster_f0.get(r).copied().flatten() };
    let n = cluster_embeddings.len();
    let mut results: Vec<ClusterMatch> = (0..n)
        .map(|_| ClusterMatch {
            matched: false,
            name: None,
            pack_id: None,
            pack_name: None,
            similarity: 0.0,
            margin: 0.0,
            candidates: vec![],
        })
        .collect();
    if n == 0 || profiles.is_empty() {
        return results;
    }
    let sim: Vec<Vec<f64>> = cluster_embeddings
        .iter()
        .map(|c| {
            let q = l2_normalize(c);
            profiles
                .iter()
                .map(|p| {
                    if q.is_empty() {
                        0.0
                    } else {
                        score_speaker_similarity_normalized(&q, p)
                    }
                })
                .collect()
        })
        .collect();
    for (i, row) in sim.iter().enumerate() {
        let mut ranked: Vec<(usize, f64)> = row.iter().cloned().enumerate().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        let best = ranked.first().map(|x| x.1).unwrap_or(0.0);
        let second = ranked.get(1).map(|x| x.1).unwrap_or(0.0);
        results[i].similarity = (best.max(0.0) * 1000.0).round() / 1000.0;
        results[i].margin = ((best - second).max(0.0) * 1000.0).round() / 1000.0;
        results[i].candidates = ranked
            .iter()
            .take(3)
            .filter(|(_, s)| *s >= threshold * 0.85)
            .map(|(idx, s)| MatchCandidate {
                name: profiles[*idx].name.clone(),
                pack_id: profiles[*idx].pack_id.clone(),
                pack_name: profiles[*idx].pack_name.clone(),
                similarity: (s * 1000.0).round() / 1000.0,
            })
            .collect();
    }
    // Пары ниже порога/margin обнуляются до венгерского алгоритма: иначе сумма
    // с неподходящей парой способна отдать имя чужому кластеру.
    let eligible_sim: Vec<Vec<f64>> = sim
        .iter()
        .enumerate()
        .map(|(r, row)| {
            (0..profiles.len())
                .map(|col| {
                    pair_eligible(row, col, &profiles[col], f0_at(r), threshold, min_margin)
                        .map_or(0.0, |(s, _)| s)
                })
                .collect()
        })
        .collect();
    let mut assigned: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    for (r, c) in linear_sum_assignment_max(&eligible_sim) {
        let Some((s, margin)) =
            pair_eligible(&sim[r], c, &profiles[c], f0_at(r), threshold, min_margin)
        else {
            continue;
        };
        assigned.insert(c, r);
        apply_cluster_match(&mut results[r], &profiles[c], s, margin);
    }
    let mut candidates: Vec<(usize, usize, f64, f64)> = Vec::new();
    for i in 0..n {
        if results[i].matched {
            continue;
        }
        let best = (0..profiles.len())
            .filter_map(|pi| {
                pair_eligible(&sim[i], pi, &profiles[pi], f0_at(i), threshold, min_margin)
                    .map(|(s, m)| (pi, s, m))
            })
            .max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((pi, best_s, margin)) = best {
            candidates.push((i, pi, best_s, margin));
        }
    }
    candidates.sort_by(|a, b| b.2.total_cmp(&a.2));
    for (i, pi, best_s, margin) in candidates {
        if results[i].matched {
            continue;
        }
        let can_assign = match assigned.get(&pi) {
            Some(&owner) => {
                let inter = cosine_similarity(&cluster_embeddings[i], &cluster_embeddings[owner]);
                inter >= SAME_SPEAKER_MERGE_SIM
            }
            None => true,
        };
        if can_assign {
            assigned.entry(pi).or_insert(i);
            apply_cluster_match(&mut results[i], &profiles[pi], best_s, margin);
        }
    }
    results
}

#[cfg(feature = "onnx")]
pub mod onnx;

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(dim: usize, idx: usize) -> Vec<f64> {
        let mut v = vec![0.0; dim];
        v[idx % dim] = 1.0;
        v
    }

    fn l2(v: Vec<f64>) -> Vec<f64> {
        l2_normalize(&v)
    }

    fn proto(id: &str, embedding: Vec<f64>, duration_sec: f64, quality: f64) -> Prototype {
        Prototype {
            id: id.to_string(),
            embedding,
            duration_sec,
            quality,
            created_at: String::new(),
            snippet_relpath: None,
            f0_median_hz: None,
        }
    }

    fn profile(name: &str, v: Vec<f64>) -> SpeakerProfile {
        SpeakerProfile {
            name: name.to_string(),
            pack_id: String::new(),
            pack_name: String::new(),
            embedding: v.clone(),
            samples_count: 1,
            updated_at: String::new(),
            prototypes: vec![proto("p1", v, 4.0, 1.0)],
            f0_median_hz: None,
        }
    }

    fn axis(first: f64, dim: usize) -> Vec<f64> {
        let mut v = vec![0.0; 8];
        v[0] = first;
        v[dim] = (1.0 - first * first).sqrt();
        v
    }

    #[test]
    fn cosine_basics() {
        assert!((cosine_similarity(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-9);
        assert!(cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-9);
    }

    #[test]
    fn hungarian_prevents_collision() {
        let spk = profile("Спикер A", unit(8, 0));
        // Оба кластера близки к профилю (косинус 0.8), но межкластерный косинус
        // 0.28 < SAME_SPEAKER_MERGE_SIM, поэтому слияние фрагментов не срабатывает
        // и один профиль должен достаться только одному кластеру.
        let c1 = l2(vec![0.8, 0.6, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        let c2 = l2(vec![0.8, -0.6, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        let res = match_voiceprints_matrix(&[c1, c2], &[spk], 0.45, 0.06);
        assert_eq!(res.len(), 2);
        assert!(res.iter().filter(|r| r.matched).count() <= 1);
    }

    #[test]
    fn unassigned_profile_claimed_by_clean_cluster() {
        let p_a = profile("Диктор A", unit(8, 0));
        let p_b = profile("Диктор B", unit(8, 1));
        let res = match_voiceprints_matrix(&[unit(8, 0), unit(8, 1)], &[p_a, p_b], 0.45, 0.03);
        assert!(res[0].matched && res[0].name.as_deref() == Some("Диктор A"));
        assert!(res[1].matched && res[1].name.as_deref() == Some("Диктор B"));
    }

    #[test]
    fn margin_gate_allows_close_top_candidate() {
        let first = profile("Спикер A", l2(vec![0.585, 0.811, 0.0, 0.0]));
        let second = profile("Спикер B", l2(vec![0.566, 0.824, 0.0, 0.0]));
        let query = l2(vec![1.0, 0.0, 0.0, 0.0]);
        let res =
            match_voiceprints_matrix(std::slice::from_ref(&query), &[first, second], 0.45, 0.015);
        assert!(res[0].matched);
        assert_eq!(res[0].name.as_deref(), Some("Спикер A"));

        let too_close = profile("Спикер B", l2(vec![0.575, 0.818, 0.0, 0.0]));
        let first = profile("Спикер A", l2(vec![0.585, 0.811, 0.0, 0.0]));
        let res = match_voiceprints_matrix(&[query], &[first, too_close], 0.45, 0.015);
        assert!(!res[0].matched);
    }

    #[test]
    fn cohort_z_rejects_hub_and_accepts_distinct() {
        let q = unit(8, 0);
        let hub = vec![
            profile("A", axis(0.52, 1)),
            profile("B", axis(0.45, 2)),
            profile("C", axis(0.45, 3)),
            profile("D", axis(0.45, 4)),
        ];
        let hub_res = match_voiceprints_matrix(std::slice::from_ref(&q), &hub, 0.45, 0.06);
        assert!(!hub_res[0].matched, "хаб-вектор не должен матчиться");
        assert!(hub_res[0].candidates.len() >= 2);

        let distinct = vec![
            profile("A", axis(0.9, 1)),
            profile("B", axis(0.2, 2)),
            profile("C", axis(0.18, 3)),
            profile("D", axis(0.16, 4)),
        ];
        let ok_res = match_voiceprints_matrix(&[q], &distinct, 0.45, 0.06);
        assert_eq!(ok_res[0].name.as_deref(), Some("A"));
    }

    #[test]
    fn weighted_top3_uses_prototype_quality() {
        let good = l2(vec![1.0, 0.0, 0.0, 0.0]);
        let noisy = l2(vec![0.6, 0.8, 0.0, 0.0]);
        let mut p = profile("A", good.clone());
        p.prototypes = vec![
            proto("good", good, 6.0, 1.0),
            proto("noisy", noisy, 0.5, 0.5),
        ];
        let score = score_speaker_similarity(&l2(vec![1.0, 0.0, 0.0, 0.0]), &p);
        assert!(score > 0.9, "качественный прототип доминирует: {score}");
    }

    #[test]
    fn heterogeneous_profile_uses_top_prototype() {
        let query = l2(vec![1.0, 0.0, 0.0, 0.0]);
        let strong = l2(vec![1.0, 0.0, 0.03, 0.0]);
        let weak = l2(vec![0.4, 0.9165, 0.0, 0.0]);
        let centroid = l2(vec![
            (strong[0] + weak[0]) / 2.0,
            (strong[1] + weak[1]) / 2.0,
            strong[2] / 2.0,
            0.0,
        ]);
        let p = SpeakerProfile {
            samples_count: 2,
            prototypes: vec![
                proto("strong", strong, 1.5, 1.0),
                proto("weak", weak, 4.0, 1.0),
            ],
            ..profile("A", centroid)
        };
        let score = score_speaker_similarity(&query, &p);
        assert!(score > 0.95, "сильный прототип вытянет score: {score}");
    }

    #[test]
    fn top_prototype_fallback_needs_gap_and_minimum() {
        let query = l2(vec![1.0, 0.0, 0.0, 0.0]);
        let make = |strong: f64, weak: f64| {
            let s = l2(vec![strong, (1.0 - strong * strong).sqrt(), 0.0, 0.0]);
            let w = l2(vec![weak, (1.0 - weak * weak).sqrt(), 0.0, 0.0]);
            let centroid = l2(vec![(s[0] + w[0]) / 2.0, (s[1] + w[1]) / 2.0, 0.0, 0.0]);
            SpeakerProfile {
                samples_count: 2,
                prototypes: vec![proto("s", s, 1.5, 1.0), proto("w", w, 4.0, 1.0)],
                ..profile("A", centroid)
            }
        };
        // top 0.92 при base ~0.91: разрыв меньше 0.15, fallback не нужен.
        assert!(score_speaker_similarity(&query, &make(0.92, 0.90)) < 0.92);
        // top ниже 0.90: fallback не включается даже при большом разрыве.
        assert!(score_speaker_similarity(&query, &make(0.88, 0.1)) < 0.8);
        // Слишком короткий top-прототип не даёт fallback.
        let mut tiny = make(0.99, 0.1);
        tiny.prototypes[0].duration_sec = 0.5;
        assert!(score_speaker_similarity(&query, &tiny) < 0.9);
    }

    #[test]
    fn weighted_centroid_ignores_noise() {
        let clean = l2(vec![1.0, 0.0, 0.0, 0.0]);
        let n1 = l2(vec![0.7, 0.7, 0.0, 0.0]);
        let n2 = l2(vec![0.7, -0.7, 0.0, 0.0]);
        let c = weighted_centroid(&[clean.clone(), n1, n2], &[8.0, 0.5, 0.5]);
        assert!(cosine_similarity(&c, &clean) > 0.996);
    }

    #[test]
    fn interval_gap_math() {
        assert!((interval_gap(5.8, 6.0, 6.1, 10.0) - 0.1).abs() < 1e-9);
        assert!(interval_gap(5.8, 6.0, 0.0, 2.0) > interval_gap(5.8, 6.0, 6.1, 10.0));
        assert_eq!(interval_gap(0.0, 5.0, 3.0, 7.0), 0.0);
    }

    #[test]
    fn hungarian_finds_optimum() {
        let mut pairs = linear_sum_assignment_max(&[vec![1.0, 0.0], vec![0.0, 1.0]]);
        pairs.sort();
        assert_eq!(pairs, vec![(0, 0), (1, 1)]);
        assert_eq!(
            linear_sum_assignment_max(&[vec![0.1], vec![0.9]]),
            vec![(1, 0)]
        );
        assert!(linear_sum_assignment_max(&[]).is_empty());
        assert!(linear_sum_assignment_max(&[vec![]]).is_empty());
    }

    #[test]
    fn hungarian_survives_non_finite_scores() {
        // +inf в матрице давал cost = inf - inf = NaN и вечный цикл поиска j1.
        let score = vec![
            vec![f64::INFINITY, 1.0],
            vec![1.0, f64::INFINITY],
            vec![f64::NAN, 0.5],
        ];
        let mut pairs = linear_sum_assignment_max(&score);
        pairs.sort();
        assert_eq!(pairs, vec![(0, 1), (1, 0)]);
    }

    #[test]
    fn deserialize_timestamp_accepts_epoch_and_rfc3339() {
        let p: SpeakerProfile = serde_json::from_str(
            r#"{"name":"A","updated_at":1745778899,"prototypes":[{"id":"p1","embedding":[0.1],"created_at":"1745778800","snippet_relpath":null}]}"#,
        )
        .unwrap();
        assert!(p.updated_at.starts_with("2025-04-27T18:34:59"));
        assert!(p.prototypes[0]
            .created_at
            .starts_with("2025-04-27T18:33:20"));
        assert_eq!(
            normalize_timestamp_rfc3339(" 2026-10-28T16:00:00Z "),
            "2026-10-28T16:00:00Z"
        );
    }

    #[test]
    fn hungarian_masks_sub_threshold_pairs_before_assignment() {
        let p_x = profile("X", unit(4, 0));
        let p_y = profile("Y", unit(4, 1));
        // A: X=0.6, Y=0.0; B: X=0.7, Y=0.3. Без маски A→X + B→Y = 0.9 побеждало B→X = 0.7.
        let a = l2(vec![0.6, 0.0, 0.8, 0.0]);
        let b = l2(vec![0.7, 0.3, 0.0, (1.0f64 - 0.49 - 0.09).sqrt()]);
        let res = match_voiceprints_matrix(&[a, b], &[p_x, p_y], 0.45, 0.015);
        assert!(res[1].matched && res[1].name.as_deref() == Some("X"));
        assert!(!res[0].matched, "чужой A не перехватывает X");
    }

    #[test]
    fn single_and_small_profile_sets_reject_weak_strangers_with_finite_margin() {
        let solo = vec![profile("Один", unit(4, 0))];
        let weak = l2(vec![0.48, (1.0f64 - 0.48 * 0.48).sqrt(), 0.0, 0.0]);
        let res = match_voiceprints_matrix(&[weak], &solo, 0.45, 0.015);
        assert!(!res[0].matched && res[0].margin.is_finite());

        let strong = l2(vec![0.65, (1.0f64 - 0.65 * 0.65).sqrt(), 0.0, 0.0]);
        let res = match_voiceprints_matrix(&[strong], &solo, 0.45, 0.015);
        assert!(res[0].matched && res[0].margin.is_finite());

        let pair = vec![profile("A", unit(4, 0)), profile("B", unit(4, 1))];
        let weak_two = l2(vec![0.47, 0.40, (1.0f64 - 0.47 * 0.47 - 0.16).sqrt(), 0.0]);
        assert!(!match_voiceprints_matrix(&[weak_two], &pair, 0.45, 0.015)[0].matched);
    }

    #[test]
    fn non_finite_embeddings_never_match_or_produce_nan() {
        let profiles = vec![profile("A", unit(4, 0))];
        let bad = vec![f64::NAN, 1.0, 0.0, 0.0];
        assert_eq!(cosine_similarity(&bad, &unit(4, 0)), 0.0);
        assert!(l2_normalize(&bad).iter().all(|x| *x == 0.0));
        let res = match_voiceprints_matrix(&[bad], &profiles, 0.45, 0.015);
        assert!(!res[0].matched);
        assert!(res[0].similarity.is_finite() && res[0].margin.is_finite());
    }

    #[test]
    fn best_profile_match_handles_empty_single_and_multiple() {
        let q = unit(4, 0);
        assert!(best_profile_match(&q, &[]).is_none());

        let one = [profile("A", l2(vec![0.8, 0.6, 0.0, 0.0]))];
        let (p, best, second) = best_profile_match(&q, &one).expect("один профиль");
        assert_eq!(p.name, "A");
        assert!((best - 0.8).abs() < 1e-9);
        assert_eq!(second, f64::NEG_INFINITY);

        let many = [
            profile("A", l2(vec![0.6, 0.8, 0.0, 0.0])),
            profile("B", l2(vec![0.9, (1.0f64 - 0.81).sqrt(), 0.0, 0.0])),
            profile("C", l2(vec![0.75, (1.0f64 - 0.75 * 0.75).sqrt(), 0.0, 0.0])),
        ];
        let (p, best, second) = best_profile_match(&q, &many).expect("несколько профилей");
        assert_eq!(p.name, "B");
        assert!((best - 0.9).abs() < 1e-9);
        assert!((second - 0.75).abs() < 1e-9);
    }

    #[test]
    fn single_prototype_profile_uses_elevated_threshold_in_cohort() {
        let single_a = profile("A", unit(4, 0));
        let other_b = profile("B", unit(4, 1));
        let q = l2(vec![0.52, 0.10, (1.0f64 - 0.52 * 0.52 - 0.01).sqrt(), 0.0]);
        let res_single = match_voiceprints_matrix(
            std::slice::from_ref(&q),
            &[single_a.clone(), other_b.clone()],
            0.45,
            0.015,
        );
        assert!(!res_single[0].matched);

        let mut multi_a = single_a;
        multi_a.samples_count = 2;
        multi_a.prototypes.push(proto("p2", unit(4, 0), 4.0, 1.0));
        let res_multi = match_voiceprints_matrix(&[q], &[multi_a, other_b], 0.45, 0.015);
        assert!(res_multi[0].matched);
        assert_eq!(res_multi[0].name.as_deref(), Some("A"));
    }

    #[test]
    fn f0_register_gate_blocks_cross_register_mid_sim_allows_high_sim() {
        let mut female = profile("A", unit(4, 0));
        female.f0_median_hz = Some(215.0);
        let mut male = profile("B", unit(4, 1));
        male.f0_median_hz = Some(128.0);
        let q_mid = l2(vec![
            0.58,
            0.05,
            (1.0f64 - 0.58 * 0.58 - 0.0025).sqrt(),
            0.0,
        ]);
        let blocked = match_voiceprints_matrix_with_f0(
            &[q_mid],
            &[Some(125.0)],
            &[female.clone(), male.clone()],
            0.45,
            0.015,
        );
        assert!(!blocked[0].matched);

        let q_high = l2(vec![
            0.72,
            0.05,
            (1.0f64 - 0.72 * 0.72 - 0.0025).sqrt(),
            0.0,
        ]);
        let allowed_high = match_voiceprints_matrix_with_f0(
            &[q_high],
            &[Some(125.0)],
            &[female.clone(), male.clone()],
            0.45,
            0.015,
        );
        assert!(allowed_high[0].matched);
        assert_eq!(allowed_high[0].name.as_deref(), Some("A"));

        let q_same_reg = l2(vec![
            0.05,
            0.58,
            (1.0f64 - 0.58 * 0.58 - 0.0025).sqrt(),
            0.0,
        ]);
        let allowed_reg = match_voiceprints_matrix_with_f0(
            &[q_same_reg],
            &[Some(125.0)],
            &[female, male],
            0.45,
            0.015,
        );
        assert!(allowed_reg[0].matched);
        assert_eq!(allowed_reg[0].name.as_deref(), Some("B"));
    }
}
