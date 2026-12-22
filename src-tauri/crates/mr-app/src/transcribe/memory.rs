//! Предохранитель по памяти для длинных записей.
//!
//! Пайплайн держит всю запись в памяти как f32 16 кГц по каналам, поэтому
//! предел задаётся не часами, а оценкой пикового RSS против доступной памяти.
//! Оценка считается до декодирования — по заголовку файла.

use std::path::Path;

/// Постоянная часть пика: модели (GigaAM/Whisper/эмбеддер), арены ONNX и
/// служебные буферы. Замер на часовой стереозаписи — около 1.2 ГиБ.
const BASE_BYTES: u64 = 1280 * 1024 * 1024;
/// Разрешаем занять не больше 80% доступной памяти.
const SHARE: f64 = 0.8;
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

pub(crate) fn peak_bytes(duration_sec: f64, channels: usize, source_rate: u32) -> u64 {
    // Декодер держит все каналы файла (до `MAX_CHANNELS`), а диаризация —
    // ещё и AGC-копию каждого используемого канала (не больше двух).
    // 0 каналов = неизвестно: считаем стерео, предохранитель должен быть осторожным.
    let decoded = if channels == 0 {
        2.0
    } else {
        channels.clamp(1, mr_audio::decode::MAX_CHANNELS) as f64
    };
    let copies = decoded + decoded.min(2.0);
    let samples = duration_sec.max(0.0) * 16_000.0 * 4.0 * copies;
    // Пока идёт декодирование, каналы ещё в исходной частоте: это транзиент
    // сверх уже посчитанных 16-кГц буферов.
    let extra_rate = f64::from(source_rate.saturating_sub(16_000));
    let decode_extra = duration_sec.max(0.0) * extra_rate * 4.0 * decoded;
    BASE_BYTES
        .saturating_add(samples as u64)
        .saturating_add(decode_extra as u64)
}

pub(crate) fn fits(need: u64, available: u64) -> bool {
    need as f64 <= available as f64 * SHARE
}

/// Защита от OOM до декодирования. При неизвестных метаданных пропускаем,
/// опираясь на физический предел памяти. Возвращает метаданные, если они прочитаны.
pub(crate) fn check(path: &Path) -> Result<Option<(f64, usize)>, String> {
    let Some((duration, channels, rate)) = mr_audio::decode::media_info(path) else {
        return Ok(None);
    };
    let need = peak_bytes(duration, channels, rate);
    let available = available_bytes();
    log::debug!(
        target: "run",
        avail_mb = available.map(|bytes| bytes / (1024 * 1024)),
        need_mb = need / (1024 * 1024),
        dur_sec = duration,
        channels = channels,
        decision = if available.is_some_and(|available| fits(need, available)) {
            "ok"
        } else if available.is_some() {
            "refuse"
        } else {
            "unknown"
        };
        "ev=memory.check"
    );
    check_peak(need, available)?;
    Ok(Some((duration, channels)))
}

fn check_peak(need: u64, available: Option<u64>) -> Result<(), String> {
    let Some(available) = available else {
        return Ok(());
    };
    if fits(need, available) {
        return Ok(());
    }
    Err(format!(
        "Для записи нужно ~{:.1} ГБ памяти, свободно ~{:.1} ГБ. \
         Закройте приложения или разбейте файл на части.",
        need as f64 / GIB,
        available as f64 / GIB
    ))
}

pub(crate) fn available_bytes() -> Option<u64> {
    crate::sysmem::available_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_counts_every_decoded_channel_and_agc_copy() {
        let unit = 3600.0 * 16_000.0 * 4.0;
        let mono = peak_bytes(3600.0, 1, 16_000);
        let stereo = peak_bytes(3600.0, 2, 16_000);
        assert_eq!((stereo - mono) as f64, 2.0 * unit);
        let six = peak_bytes(3600.0, 6, 16_000);
        assert_eq!((six - mono) as f64, 6.0 * unit);
        assert_eq!(peak_bytes(3600.0, 8, 16_000) - six, (2.0 * unit) as u64);
        assert_eq!(
            peak_bytes(3600.0, 64, 16_000),
            peak_bytes(3600.0, 8, 16_000)
        );
        assert_eq!(peak_bytes(0.0, 2, 16_000), BASE_BYTES);
        // Импорт 48 кГц: транзиент декодера втрое больше 16-кГц буфера.
        assert_eq!(
            peak_bytes(3600.0, 2, 48_000) - stereo,
            (3600.0 * 32_000.0 * 4.0 * 2.0) as u64
        );
    }

    #[test]
    fn refuses_only_when_available_memory_is_short() {
        assert!(fits(79, 100));
        assert!(!fits(81, 100));
        assert!(fits(peak_bytes(3600.0, 2, 16_000), 6 * 1024 * 1024 * 1024));
        assert!(!fits(
            peak_bytes(10.0 * 3600.0, 2, 16_000),
            6 * 1024 * 1024 * 1024
        ));
    }

    #[test]
    fn refusal_names_needed_and_available() {
        let gib = 1024 * 1024 * 1024;
        let err = check_peak(6 * gib, Some(4 * gib)).unwrap_err();
        assert!(err.contains("6.0 ГБ") && err.contains("4.0 ГБ"), "{err}");
        assert!(check_peak(gib, Some(8 * gib)).is_ok());
        assert!(check_peak(u64::MAX, None).is_ok());
    }
}
