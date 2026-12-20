//! Linux: PipeWire/PulseAudio через `libpulse` — без внешних утилит.
//!
//! Основной путь: прямая работа с системной библиотекой PulseAudio
//! (загружается через `dlopen`, поэтому бинарник собирается без
//! dev-зависимостей и работает в Flatpak). Работает и с обычным
//! PulseAudio, и с его совместимым сервером внутри PipeWire.
//!
//! Резервный путь — утилиты `pw-record`/`parec` (см. `cli.rs`), если
//! системной библиотеки в системе нет.

use std::path::Path;
use std::sync::atomic::Ordering;

use super::cli;
use super::pulse;
use super::stream::{s16le_to_f32_into, RawWriter};
use super::{AudioError, CaptureStream, DeviceCatalog, DeviceInfo, Result, StreamKind};

pub fn devices() -> DeviceCatalog {
    let mut catalog = DeviceCatalog {
        platform: "linux".to_string(),
        ..Default::default()
    };
    let Ok(lib) = pulse::lib() else {
        return cli_catalog();
    };
    let Ok(devices) = lib.devices() else {
        return cli_catalog();
    };
    for src in &devices.sources {
        let name = if src.description.is_empty() {
            src.name.clone()
        } else {
            src.description.clone()
        };
        let info = DeviceInfo {
            id: src.name.clone(),
            name,
            muted: src.muted,
            system: src.monitor,
        };
        if src.monitor {
            catalog.system.push(info);
        } else {
            catalog.inputs.push(info);
        }
    }
    // Микрофон по умолчанию: дефолт сервера, если он не монитор.
    if let Some(def) = devices.default_source.as_ref() {
        if catalog.inputs.iter().any(|i| &i.id == def) {
            catalog.default_input = Some(def.clone());
        }
    }
    if catalog.default_input.is_none() {
        catalog.default_input = catalog.inputs.first().map(|i| i.id.clone());
    }
    if let Some(sink) = devices.default_sink.as_ref() {
        let monitor = format!("{sink}.monitor");
        if catalog.system.iter().any(|s| s.id == monitor) {
            catalog.default_system = Some(monitor);
        }
    }
    if catalog.default_system.is_none() {
        catalog.default_system = catalog.system.first().map(|s| s.id.clone());
    }
    catalog
}

fn cli_catalog() -> DeviceCatalog {
    let mut catalog = DeviceCatalog {
        platform: "linux".to_string(),
        ..Default::default()
    };
    let sources = cli::pactl_sources();
    for src in &sources {
        let monitor = src.ends_with(".monitor");
        let info = DeviceInfo {
            id: src.clone(),
            // У монитора полное имя и есть название («<sink>.monitor»);
            // хвост после точки сделал бы все мониторы безымянными «monitor».
            name: if monitor {
                src.clone()
            } else {
                src.rsplit('.').next().unwrap_or(src).to_string()
            },
            muted: false,
            system: monitor,
        };
        if monitor {
            catalog.system.push(info);
        } else {
            catalog.inputs.push(info);
        }
    }
    catalog.default_input = catalog.inputs.first().map(|i| i.id.clone());
    catalog.default_system = cli::pactl_default_monitor_from(&sources);
    catalog
}

pub fn start_stream(
    kind: StreamKind,
    device: Option<&str>,
    path: &Path,
    rate: u32,
) -> Result<CaptureStream> {
    if let Ok(lib) = pulse::lib() {
        let stream_name = match kind {
            StreamKind::Microphone => "microphone",
            StreamKind::System => "system-audio",
        };
        match lib.open_capture(device, stream_name, rate) {
            Ok(handle) => return spawn_pulse(lib, handle, path.to_path_buf()),
            Err(e) => eprintln!("libpulse: {e}"),
        }
    }
    // Резервный путь: внешняя утилита (нужно явное имя устройства).
    let device = match device {
        Some(d) => d.to_string(),
        None => match kind {
            StreamKind::Microphone => cli::pactl_sources()
                .into_iter()
                .find(|s| !s.ends_with(".monitor"))
                .ok_or_else(|| AudioError::NoDevice("микрофон не найден".to_string()))?,
            StreamKind::System => cli::pactl_default_monitor()
                .ok_or_else(|| AudioError::NoDevice("монитор выхода не найден".to_string()))?,
        },
    };
    cli::start(&device, path, rate)
}

/// Держит поток PulseAudio закрытым при любом выходе, включая сбой spawn потока.
struct PulseHandle {
    lib: &'static pulse::PulseLib,
    handle: Option<pulse::StreamHandle>,
}

impl PulseHandle {
    fn new(lib: &'static pulse::PulseLib, handle: pulse::StreamHandle) -> Self {
        Self {
            lib,
            handle: Some(handle),
        }
    }

    fn get(&self) -> &pulse::StreamHandle {
        self.handle.as_ref().expect("поток открыт до закрытия")
    }

    fn close(&mut self) {
        if let Some(handle) = self.handle.take() {
            self.lib.close(handle);
        }
    }
}

impl Drop for PulseHandle {
    fn drop(&mut self) {
        self.close();
    }
}

/// Поток записи через `libpulse`: чтение s16le и запись в общий формат f32.
///
/// Ошибки диска не глотаются молча: первая ошибка сохраняется и репортится
/// в stderr (тихая порча данных пользователя хуже видимой неудачи).
fn spawn_pulse(
    lib: &'static pulse::PulseLib,
    handle: pulse::StreamHandle,
    path: std::path::PathBuf,
) -> Result<CaptureStream> {
    let mut writer = RawWriter::create(&path)
        .map_err(|e| AudioError::Record(format!("не создан файл записи: {e}")))?;
    let mut handle = PulseHandle::new(lib, handle);
    let stream = CaptureStream::spawn(path.clone(), move |_path, level, stop| {
        let mut io_error: Option<std::io::Error> = None;
        let mut buf = vec![0u8; 1024];
        let mut samples = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            match lib.read(handle.get(), &mut buf) {
                Ok(n) => {
                    s16le_to_f32_into(&buf[..n], &mut samples);
                    if samples.is_empty() {
                        continue;
                    }
                    level.update(&samples);
                    if let Err(e) = writer.write_samples(&samples) {
                        io_error.get_or_insert(e);
                        break;
                    }
                }
                Err(e) => {
                    eprintln!("Захват звука прерван: {e}");
                    break;
                }
            }
        }
        handle.close();
        let _ = writer.flush();
        if let Some(e) = io_error {
            eprintln!("Ошибка диска при записи звука: {e}");
        }
    });
    if stream.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    stream
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_linux_capture() {
        let cat = devices();
        // CI-раннер без звуковой карты — не повод падать: это hardware-тест.
        if cat.inputs.is_empty() || cat.default_input.is_none() {
            eprintln!("skip: микрофон не найден");
            return;
        }
        let dir = std::env::temp_dir().join(format!("test_cap_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("test.f32");
        let mut stream = start_stream(
            StreamKind::Microphone,
            cat.default_input.as_deref(),
            &path,
            16000,
        )
        .expect("start_stream failed");
        std::thread::sleep(std::time::Duration::from_millis(300));
        let t_stop = std::time::Instant::now();
        stream.stop();
        assert!(
            t_stop.elapsed() < std::time::Duration::from_millis(300),
            "остановка должна быть быстрой (< 300 мс)"
        );
        let samples = crate::capture::stream::read_raw_f32(&path).expect("read failed");
        assert!(!samples.is_empty(), "должны быть записаны сэмплы");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
