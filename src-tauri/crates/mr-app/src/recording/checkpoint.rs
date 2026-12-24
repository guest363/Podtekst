use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

pub(super) struct WavCheckpoint {
    stop: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl WavCheckpoint {
    pub(super) fn start(
        out: &Path,
        mic_path: PathBuf,
        sys_path: Option<PathBuf>,
        mix: bool,
    ) -> Result<Arc<Self>, String> {
        let spec = hound::WavSpec {
            channels: if mix { 1 } else { 2 },
            sample_rate: 16000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let writer = hound::WavWriter::create(out, spec).map_err(|e| e.to_string())?;
        let checkpoint = Arc::new(Self {
            stop: Arc::new(AtomicBool::new(false)),
            worker: Mutex::new(None),
        });
        let stop = checkpoint.stop.clone();
        let handle = std::thread::Builder::new()
            .name("mr-wav-checkpoint".to_string())
            .spawn(move || {
                let mut writer = CheckpointWriter {
                    writer,
                    mic_path,
                    sys_path,
                    mic_offset: 0,
                    sys_offset: 0,
                    mic_pending: Vec::new(),
                    sys_pending: Vec::new(),
                    mix,
                };
                loop {
                    for _ in 0..30 {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        std::thread::sleep(Duration::from_secs(1));
                    }
                    if let Err(e) = writer.append_and_flush() {
                        crate::note!("Ошибка чекпоинта WAV: {e}");
                        break;
                    }
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                }
            })
            .map_err(|e| format!("не создан поток чекпоинтов WAV: {e}"))?;
        *checkpoint.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        Ok(checkpoint)
    }

    pub(super) fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = handle.join();
        }
    }
}

impl Drop for WavCheckpoint {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) struct CheckpointWriter {
    pub(super) writer: hound::WavWriter<std::io::BufWriter<std::fs::File>>,
    pub(super) mic_path: PathBuf,
    pub(super) sys_path: Option<PathBuf>,
    pub(super) mic_offset: u64,
    pub(super) sys_offset: u64,
    pub(super) mic_pending: Vec<f32>,
    pub(super) sys_pending: Vec<f32>,
    pub(super) mix: bool,
}

impl CheckpointWriter {
    pub(super) fn append_and_flush(&mut self) -> Result<(), String> {
        self.mic_pending
            .extend(read_new_samples(&self.mic_path, &mut self.mic_offset)?);
        if let Some(path) = self.sys_path.as_ref() {
            self.sys_pending
                .extend(read_new_samples(path, &mut self.sys_offset)?);
        }
        let has_sys = self.sys_path.is_some();
        // Системный канал мог остановиться (AirPods): не замираем на min(),
        // иначе чекпоинт перестаёт писать и микрофон.
        let sys_peak = self
            .sys_pending
            .iter()
            .fold(0.0f32, |acc, &s| acc.max(s.abs()));
        let sys_live = has_sys && sys_peak >= 1e-5;
        let count = self.mic_pending.len().max(self.sys_pending.len());
        for i in 0..count {
            let mic = self.mic_pending.get(i).copied().unwrap_or(0.0);
            let sys = self.sys_pending.get(i).copied().unwrap_or(0.0);
            if self.mix {
                let sample = if sys_live { (mic + sys) * 0.5 } else { mic };
                self.writer
                    .write_sample(pcm(sample))
                    .map_err(|e| e.to_string())?;
            } else {
                self.writer
                    .write_sample(pcm(mic))
                    .map_err(|e| e.to_string())?;
                self.writer
                    .write_sample(pcm(sys))
                    .map_err(|e| e.to_string())?;
            }
        }
        self.mic_pending.drain(..count.min(self.mic_pending.len()));
        self.sys_pending.drain(..count.min(self.sys_pending.len()));
        // hound обновляет RIFF/data lengths и оставляет валидный WAV на этом месте.
        self.writer.flush().map_err(|e| e.to_string())
    }
}

fn read_new_samples(path: &Path, offset: &mut u64) -> Result<Vec<f32>, String> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    file.seek(SeekFrom::Start(*offset))
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let complete = bytes.len() / 4 * 4;
    *offset += complete as u64;
    Ok(bytes[..complete]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect())
}

pub(super) fn pcm(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32767.0) as i16
}
