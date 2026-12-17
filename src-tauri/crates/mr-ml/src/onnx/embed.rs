//! Голосовые эмбеддинги через ONNX-экстрактор 3D-Speaker ERes2NetV2
//! (`eres2netv2_emb.onnx`, пространство `eres2netv2-192-v1`).
//! Вход — fbank [N, T, 80] (см. `features::eres2netv2_fbank`), выход — N
//! 192-мерных L2-нормализованных вектора. Старые pyannote/wespeaker-модели
//! (вход [N,T,80], 256-dim) также принимаются — пространство различается
//! размерностью вектора.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::accel::{ExecutionProviderKind, SessionProfile};
use super::features::eres2netv2_fbank;
use super::session::{outputs_are_finite, OrtSession};
use crate::{l2_normalize, EMBEDDING_DIM};

const LEGACY_EMBEDDING_DIM: usize = 256;
const MIN_SAMPLES: usize = 6_400;
const MIN_SHORT_SAMPLES: usize = 3_200;
/// Батч только для окон одинаковой длины: ERes2NetV2 чувствителен к нулевому
/// паддингу, поэтому разнородные окна считаются по одному.
pub const EMBED_BATCH: usize = 8;
/// Окна квантуются вниз до 100 мс, чтобы окна одной реплики попадали в общий
/// батч: потеря хвоста ≤100 мс, зато рабочих батчей заметно больше.
const LENGTH_BUCKET: usize = 1_600;

pub struct EmbeddingExtractor {
    session: OrtSession,
    /// Доп. CPU-сессии: батчи независимы, поэтому делятся между сессиями через work-stealing.
    workers: Vec<OrtSession>,
    model_path: std::path::PathBuf,
    target_workers: usize,
    workers_initialized: bool,
    input_name: String,
    /// Прогоны сессии и окна в них с момента последнего `take_counts` (без прогрева).
    runs: usize,
    windows: usize,
}

fn pick_embed_input(session: &OrtSession) -> Result<String, String> {
    ["fbank_features", "speech", "fbank", "features", "x"]
        .iter()
        .find(|n| session.has_input(n))
        .map(|s| s.to_string())
        .or_else(|| session.input_names.first().cloned())
        .ok_or_else(|| "у embedding-модели нет входов".to_string())
}

impl EmbeddingExtractor {
    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let session =
            OrtSession::load_with_probe(path, 0, SessionProfile::GpuPreferred, |session| {
                let warmup_fbank = eres2netv2_fbank(&vec![0.0; 16_000]);
                let frames = warmup_fbank.len();
                let mut flat_probe = Vec::with_capacity(frames * 80);
                for row in &warmup_fbank {
                    flat_probe.extend_from_slice(row);
                }
                let input_name = pick_embed_input(session)?;
                let mut inputs = HashMap::new();
                inputs.insert(input_name, (vec![1i64, frames as i64, 80], flat_probe));
                let out = session.run_f32(inputs)?;
                if !outputs_are_finite(&out) {
                    return Err("embed probe: нечисловой выход".to_string());
                }
                let valid_dim = [EMBEDDING_DIM, LEGACY_EMBEDDING_DIM]
                    .into_iter()
                    .any(|dim| out.values().any(|(_, data)| data.len() == dim));
                if !valid_dim {
                    return Err("embed probe: неожиданная размерность выхода".to_string());
                }
                Ok(())
            })?;
        let input_name = pick_embed_input(&session)?;
        let target_workers = if session.provider() == ExecutionProviderKind::Cpu {
            bench_workers().unwrap_or_else(default_cpu_workers)
        } else {
            1
        };
        let mut model = Self {
            session,
            workers: Vec::new(),
            model_path: path.to_path_buf(),
            target_workers,
            workers_initialized: target_workers <= 1,
            input_name,
            runs: 0,
            windows: 0,
        };
        if model.session.provider() == ExecutionProviderKind::Cpu {
            // Первый прогон выделяет арены ORT; на GPU этот прогон уже сделал probe.
            let started = std::time::Instant::now();
            let warm = vec![0.0; 16_000];
            if let Err(error) = model.embed(&warm) {
                log::debug!(
                    target: "model",
                    error = error;
                    "ev=model.warmup"
                );
            } else {
                log::debug!(
                    target: "model",
                    elapsed_ms = started.elapsed().as_millis() as u64;
                    "ev=model.warmup"
                );
            }
        }
        model.take_counts();
        Ok(model)
    }

    pub fn prewarm_workers(&mut self) {
        if self.workers_initialized || self.target_workers <= 1 {
            return;
        }
        self.spawn_workers();
    }

    fn ensure_workers(&mut self, batch_count: usize, total_windows: usize) {
        if self.workers_initialized
            || !should_spawn_workers(self.target_workers, batch_count, total_windows)
        {
            return;
        }
        self.spawn_workers();
    }

    fn spawn_workers(&mut self) {
        // Доп. сессии открываем однократно: при ошибке повторные попытки тормозили бы каждый вызов.
        self.workers_initialized = true;
        let model_path = &self.model_path;
        let extra = self.target_workers - 1;
        let loaded: Vec<Result<OrtSession, String>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..extra)
                .map(|_| {
                    scope.spawn(move || {
                        OrtSession::load_with_profile(model_path, 0, SessionProfile::CpuOnly)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|_| Err("поток загрузки embed-воркера упал".to_string()))
                })
                .collect()
        });
        for item in loaded {
            match item {
                Ok(session) => self.workers.push(session),
                Err(error) => {
                    log::warn!(target: "model", error = error; "ev=model.worker_load_failed");
                }
            }
        }
    }

    /// `(прогоны, окна)` и сброс: `окна / прогоны` — реальное заполнение батча.
    pub fn take_counts(&mut self) -> (usize, usize) {
        (
            std::mem::take(&mut self.runs),
            std::mem::take(&mut self.windows),
        )
    }

    pub fn provider(&self) -> ExecutionProviderKind {
        self.session.provider()
    }

    /// Короткие фрагменты (< 0.4 с) отклоняются из-за недостатка речевых данных.
    pub fn embed(&mut self, samples_16k: &[f32]) -> Result<Option<Vec<f64>>, String> {
        Ok(self.embed_batch(&[samples_16k])?.pop().flatten())
    }

    /// Батчевый инференс: окна квантуются вниз до 100 мс и идут одним
    /// тензором [N, T, 80], паддинга нет. Невалидные окна остаются `None`.
    pub fn embed_batch(&mut self, chunks: &[&[f32]]) -> Result<Vec<Option<Vec<f64>>>, String> {
        let mode = if chunks.len() > 1 {
            BatchMode::Quantized
        } else {
            BatchMode::Exact
        };
        self.embed_batch_inner(chunks, mode)
    }

    /// Параллельный инференс без квантования длины до 100 мс — для верификации голосовых профилей.
    pub fn embed_batch_exact(
        &mut self,
        chunks: &[&[f32]],
    ) -> Result<Vec<Option<Vec<f64>>>, String> {
        self.embed_batch_inner(chunks, BatchMode::Exact)
    }

    /// Точечный инференс коротких реплик от 200 мс без квантования длины — для проверки
    /// уже готовыми центроидами спикеров без загрязнения AHC-кластеризации.
    pub fn embed_batch_short(
        &mut self,
        chunks: &[&[f32]],
    ) -> Result<Vec<Option<Vec<f64>>>, String> {
        self.embed_batch_inner(chunks, BatchMode::Short)
    }

    fn embed_batch_inner(
        &mut self,
        chunks: &[&[f32]],
        mode: BatchMode,
    ) -> Result<Vec<Option<Vec<f64>>>, String> {
        let mut results = vec![None; chunks.len()];
        let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        let min_samples = mode.min_samples();
        let quantize = mode.quantize();
        for (index, chunk) in chunks.iter().enumerate() {
            if chunk.len() >= min_samples {
                let length = if quantize {
                    (chunk.len() / LENGTH_BUCKET) * LENGTH_BUCKET
                } else {
                    chunk.len()
                };
                groups.entry(length).or_default().push(index);
            }
        }
        let planned_sessions = if !self.workers.is_empty() {
            1 + self.workers.len()
        } else if !self.workers_initialized {
            self.target_workers
        } else {
            1
        };
        let natural_batches: usize = groups
            .values()
            .map(|indices| indices.len().div_ceil(EMBED_BATCH))
            .sum();
        // Дробим группы короче EMBED_BATCH только когда естественных батчей не хватает на воркеров.
        let split_for_parallel = planned_sessions > 1 && natural_batches < planned_sessions * 2;
        let mut batches: Vec<(usize, &[usize])> = groups
            .iter()
            .flat_map(|(&length, indices)| {
                let chunk_size = if split_for_parallel && indices.len() >= 4 {
                    EMBED_BATCH
                        .min(indices.len().div_ceil(planned_sessions))
                        .max(2)
                } else {
                    EMBED_BATCH
                };
                indices.chunks(chunk_size).map(move |b| (length, b))
            })
            .collect();
        // Длинные и плотные батчи идут первыми (LPT), чтобы хвостовой батч не задерживал остальных.
        batches.sort_by_key(|a| std::cmp::Reverse(a.0 * a.1.len()));
        let total_windows: usize = batches.iter().map(|(_, b)| b.len()).sum();
        self.ensure_workers(batches.len(), total_windows);
        let Self {
            session,
            workers,
            input_name,
            ..
        } = self;
        let input_name = input_name.as_str();
        let outputs: Vec<GroupOutput> = if workers.is_empty() || batches.len() < 2 {
            batches
                .iter()
                .map(|&(length, batch)| run_group(session, input_name, chunks, length, batch))
                .collect::<Result<_, _>>()?
        } else {
            let mut sessions: Vec<&mut OrtSession> =
                std::iter::once(session).chain(workers.iter_mut()).collect();
            let batches = &batches;
            let next_idx = AtomicUsize::new(0);
            let run_worker = |sess: &mut OrtSession| -> Result<Vec<GroupOutput>, String> {
                let mut local = Vec::new();
                loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    let Some(&(length, batch)) = batches.get(idx) else {
                        break;
                    };
                    local.push(run_group(sess, input_name, chunks, length, batch)?);
                }
                Ok(local)
            };
            let (first, rest) = sessions.split_first_mut().expect("sessions не пуст");
            std::thread::scope(|scope| {
                let handles: Vec<_> = rest
                    .iter_mut()
                    .map(|sess| scope.spawn(|| run_worker(sess)))
                    .collect();
                let mut all = run_worker(first)?;
                for handle in handles {
                    let part = handle
                        .join()
                        .unwrap_or_else(|_| Err("embed-воркер упал".to_string()))?;
                    all.extend(part);
                }
                Ok::<Vec<GroupOutput>, String>(all)
            })?
        };
        for (batch, vectors) in outputs {
            if batch > 0 {
                self.runs += 1;
                self.windows += batch;
            }
            for (index, vector) in vectors {
                results[index] = Some(vector);
            }
        }
        Ok(results)
    }
}

fn should_spawn_workers(target_workers: usize, batch_count: usize, total_windows: usize) -> bool {
    target_workers > 1 && batch_count >= target_workers && total_windows >= target_workers * 2
}

fn default_workers(logical_cpus: usize) -> usize {
    match logical_cpus {
        0..=7 => 1,
        8..=15 => 2,
        _ => 3,
    }
}

fn default_cpu_workers() -> usize {
    default_workers(
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1),
    )
}

/// Только для замеров (`MR_DIAR_BENCH=1`): `MR_EMBED_WORKERS=2` — число CPU-сессий.
fn bench_workers() -> Option<usize> {
    if std::env::var("MR_DIAR_BENCH").as_deref() != Ok("1") {
        return None;
    }
    std::env::var("MR_EMBED_WORKERS")
        .ok()?
        .trim()
        .parse()
        .ok()
        .filter(|&n: &usize| n >= 1)
}

/// Размер прогона (0 — ничего не считали) и валидные векторы по индексам окон.
type GroupOutput = (usize, Vec<(usize, Vec<f64>)>);

fn run_group(
    session: &mut OrtSession,
    input_name: &str,
    chunks: &[&[f32]],
    length: usize,
    indices: &[usize],
) -> Result<GroupOutput, String> {
    // Одно плохое окно не должно обнулять всю пачку: строки тензора
    // привязаны к индексам, поэтому отбрасываем только его.
    let mut features = Vec::with_capacity(indices.len());
    let mut rows: Vec<usize> = Vec::with_capacity(indices.len());
    let mut frames = 0usize;
    for &index in indices {
        let samples = &chunks[index][..length.min(chunks[index].len())];
        let fbank = eres2netv2_fbank(samples);
        if fbank.is_empty() || (frames != 0 && fbank.len() != frames) {
            continue;
        }
        frames = fbank.len();
        features.push(fbank);
        rows.push(index);
    }
    if features.is_empty() {
        return Ok((0, Vec::new()));
    }

    let batch = features.len();
    let mut flat = Vec::with_capacity(batch * frames * 80);
    for fbank in &features {
        for values in fbank {
            flat.extend_from_slice(values);
        }
    }
    let shape = vec![batch as i64, frames as i64, 80];
    let mut inputs = HashMap::new();
    inputs.insert(input_name.to_string(), (shape, flat));
    let out = session.run_f32(inputs)?;
    let dim = [EMBEDDING_DIM, LEGACY_EMBEDDING_DIM]
        .into_iter()
        .find(|&dim| out.values().any(|(_, data)| data.len() == batch * dim))
        .ok_or_else(|| "embedding-модель вернула неожиданную размерность".to_string())?;
    let data = out
        .values()
        .find(|(_, data)| data.len() == batch * dim)
        .map(|(_, data)| data.as_slice())
        .ok_or_else(|| "embedding-модель не вернула вектор".to_string())?;
    let mut vectors = Vec::with_capacity(batch);
    for (row, &index) in rows.iter().enumerate() {
        let vector: Vec<f64> = data[row * dim..(row + 1) * dim]
            .iter()
            .map(|&x| x as f64)
            .collect();
        let norm = vector.iter().map(|x| x * x).sum::<f64>().sqrt();
        // Нулевой вектор модель отдаёт на тишине: он не несёт голоса и,
        // попав в прототипы, одинаково «близок» ко всем дикторам.
        if norm.is_finite() && norm >= 1e-6 {
            vectors.push((index, l2_normalize(&vector)));
        }
    }
    Ok((batch, vectors))
}

#[derive(Clone, Copy)]
enum BatchMode {
    Quantized,
    Exact,
    Short,
}

impl BatchMode {
    fn min_samples(self) -> usize {
        match self {
            Self::Quantized | Self::Exact => MIN_SAMPLES,
            Self::Short => MIN_SHORT_SAMPLES,
        }
    }

    fn quantize(self) -> bool {
        matches!(self, Self::Quantized)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_mode_accepts_200ms_without_quantizing_and_builds_fbank() {
        assert_eq!(BatchMode::Exact.min_samples(), 6_400);
        assert_eq!(BatchMode::Short.min_samples(), 3_200);
        assert!(BatchMode::Quantized.quantize());
        assert!(!BatchMode::Short.quantize());
        assert_eq!(eres2netv2_fbank(&vec![0.0; MIN_SHORT_SAMPLES]).len(), 18);
    }
}
