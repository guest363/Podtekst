use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use serde_json::json;

use super::{hdr, percent_decode};
use crate::config::save_dir;
use crate::recording::now_secs;

const AUDIO_EXTS: &[&str] = &["mp3", "wav", "m4a", "ogg", "flac", "aac", "opus"];
const VIDEO_EXTS: &[&str] = &["mp4", "mkv", "mov", "avi", "webm", "m4v"];

pub(super) fn is_media_ext(ext: &str) -> bool {
    AUDIO_EXTS.contains(&ext) || VIDEO_EXTS.contains(&ext)
}

pub(super) fn is_video_ext(ext: &str) -> bool {
    VIDEO_EXTS.contains(&ext)
}

pub(super) fn is_video_path(p: &Path) -> bool {
    p.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .map(|e| is_video_ext(&e))
        .unwrap_or(false)
}

/// Android: видео требует внешнего ffmpeg, которого в APK нет. UI скрывает
/// импорт видео, а сервер дополнительно отклоняет такие файлы.
pub(super) fn video_supported() -> bool {
    !cfg!(target_os = "android")
}

/// Верхняя граница кэшей листинга: без неё удалённые записи оставались в памяти навсегда.
const CACHE_LIMIT: usize = 4096;

type FileCache = std::collections::HashMap<String, (u64, u64, f64)>;

fn cached_value(
    cache: &Mutex<FileCache>,
    key: String,
    len: u64,
    mtime: u64,
    compute: impl FnOnce() -> f64,
) -> f64 {
    if let Ok(guard) = cache.lock() {
        if let Some((l, m, d)) = guard.get(&key) {
            if *l == len && *m == mtime {
                return *d;
            }
        }
    }
    let d = compute();
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= CACHE_LIMIT {
            guard.clear(); // простое вытеснение: локальная библиотека записей мала
        }
        guard.insert(key, (len, mtime, d));
    }
    d
}

/// Длительность файла с кэшем по (путь, размер, mtime): `ffprobe` — внешний процесс,
/// а список записей запрашивается при каждом обновлении UI.
fn media_duration_cached(path: &Path, len: u64, mtime: u64) -> f64 {
    let cache = DURATION_CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    cached_value(
        cache,
        path.to_string_lossy().to_string(),
        len,
        mtime,
        || mr_audio::decode::media_duration_sec(path).unwrap_or(0.0),
    )
}

/// Сброс после установки ffprobe: старые длительности прочитаны прежней версией.
pub(crate) fn invalidate_durations() {
    if let Some(cache) = DURATION_CACHE.get() {
        if let Ok(mut guard) = cache.lock() {
            guard.clear();
        }
    }
}

static DURATION_CACHE: OnceLock<Mutex<FileCache>> = OnceLock::new();

/// Число спикеров из .transcript.json с кэшем: без него каждый листинг
/// парсил мегабайтные JSON всех записей.
fn speakers_count_cached(path: &Path, len: u64, mtime: u64) -> u64 {
    static CACHE: OnceLock<Mutex<FileCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    cached_value(
        cache,
        path.to_string_lossy().to_string(),
        len,
        mtime,
        || {
            let text = match std::fs::read_to_string(path) {
                Ok(text) => text,
                Err(error) => {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        log::warn!(
                            target: "json",
                            path = crate::logging::file_token(path),
                            error = error.to_string();
                            "ev=json.load"
                        );
                    }
                    return 0.0;
                }
            };
            let data: serde_json::Value = match serde_json::from_str(&text) {
                Ok(value) => value,
                Err(error) => {
                    log::warn!(
                        target: "json",
                        path = crate::logging::file_token(path),
                        error = error.to_string();
                        "ev=json.load"
                    );
                    return 0.0;
                }
            };
            let meta = data.get("meta");
            let count = meta
                .and_then(|m| m.get("speakers_info"))
                .and_then(|s| s.as_array())
                .map(|a| a.len())
                .unwrap_or(0)
                .max(
                    meta.and_then(|m| m.get("speakers"))
                        .and_then(|s| s.as_array())
                        .map(|a| a.len())
                        .unwrap_or(0),
                );
            if count > 0 {
                count as f64
            } else {
                data.get("utterances")
                    .and_then(|u| u.as_array())
                    .map(|arr| {
                        let set: std::collections::HashSet<_> = arr
                            .iter()
                            .filter_map(|x| x.get("speaker").and_then(|s| s.as_str()))
                            .collect();
                        set.len()
                    })
                    .unwrap_or(0) as f64
            }
        },
    ) as u64
}

pub(super) fn recordings_list() -> Vec<serde_json::Value> {
    let dir = save_dir();
    let mut out = vec![];
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return out;
    };
    let registry = crate::media_registry::load_registry();
    for entry in rd.flatten() {
        let p = entry.path();
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if !is_media_ext(&ext) || registry.is_hidden(&p) {
            continue;
        }
        let md = entry.metadata().ok();
        let (size_mb, mtime, file_len) = md
            .map(|m| {
                let sz = m.len() as f64 / 1048576.0;
                let len = m.len();
                let mt = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                ((sz * 100.0).round() / 100.0, mt, len)
            })
            .unwrap_or((0.0, 0, 0));
        let duration_sec = (media_duration_cached(&p, file_len, mtime) * 10.0).round() / 10.0;
        let stem = p
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let jp = dir.join(format!("{stem}.transcript.json"));
        let has_transcript = jp.exists() && dir.join(format!("{stem}.md")).exists();
        let has_summary = crate::summary::has_summary(&dir, &stem);
        let (jp_len, jp_mtime) = jp
            .metadata()
            .ok()
            .map(|m| {
                let len = m.len();
                let mt = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                (len, mt)
            })
            .unwrap_or((0, 0));
        let speakers_count = if jp_len > 0 {
            speakers_count_cached(&jp, jp_len, jp_mtime)
        } else {
            0
        };
        let date = chrono::DateTime::from_timestamp(mtime as i64, 0)
            .map(|dt| {
                chrono::DateTime::<chrono::Local>::from(dt)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_default();
        let is_video = is_video_ext(&ext);
        out.push(json!({
            "name": p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
            "path": p.to_string_lossy(),
            "is_video": is_video,
            "size_mb": size_mb,
            "duration_sec": duration_sec,
            "mtime": mtime,
            "date": date,
            "has_transcript": has_transcript,
            "has_summary": has_summary,
            "speakers_count": speakers_count,
            "owned": registry.is_owned(&p),
        }));
    }
    out.sort_by_key(|v| std::cmp::Reverse(v.get("mtime").and_then(|x| x.as_u64()).unwrap_or(0)));
    out
}

fn file_stamp(path: &Path) -> (u64, u64) {
    path.metadata()
        .ok()
        .map(|m| {
            let mt = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            (m.len(), mt)
        })
        .unwrap_or((0, 0))
}

struct SearchEntry {
    source: &'static str,
    time_sec: Option<f64>,
    speaker: String,
    text: String,
    lower: String,
}

#[derive(serde::Serialize)]
pub(super) struct SearchMatch {
    pub(super) path: String,
    pub(super) source: &'static str,
    pub(super) time_sec: Option<f64>,
    pub(super) speaker: String,
    pub(super) snippet: String,
    pub(super) count: usize,
}

fn build_search_entries(jp: &Path, jp_len: u64, sp: &Path, sp_len: u64) -> Vec<SearchEntry> {
    let mut entries = Vec::new();
    if jp_len > 0 {
        if let Ok(raw) = std::fs::read_to_string(jp) {
            if let Ok(data) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(arr) = data.get("utterances").and_then(|u| u.as_array()) {
                    for u in arr {
                        let speaker = u
                            .get("speaker")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let text = u
                            .get("text")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if speaker.is_empty() && text.is_empty() {
                            continue;
                        }
                        let lower = format!("{speaker}\n{text}").to_lowercase();
                        entries.push(SearchEntry {
                            source: "transcript",
                            time_sec: u.get("start").and_then(|v| v.as_f64()),
                            speaker,
                            text,
                            lower,
                        });
                    }
                }
            }
        }
    }
    if sp_len > 0 {
        if let Ok(summary) = std::fs::read_to_string(sp) {
            for line in summary.lines().map(str::trim).filter(|l| !l.is_empty()) {
                entries.push(SearchEntry {
                    source: "summary",
                    time_sec: None,
                    speaker: String::new(),
                    text: line.to_string(),
                    lower: line.to_lowercase(),
                });
            }
        }
    }
    entries
}

fn make_snippet(text: &str, q_lower: &str) -> String {
    const MAX_CHARS: usize = 100;
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = clean.chars().collect();
    if chars.len() <= MAX_CHARS {
        return clean;
    }
    let lower = clean.to_lowercase();
    let match_char = lower
        .find(q_lower)
        .map(|byte_idx| lower[..byte_idx].chars().count())
        .unwrap_or(0);
    let start = match_char.saturating_sub(32);
    let end = (start + MAX_CHARS).min(chars.len());
    let start = if end == chars.len() {
        end.saturating_sub(MAX_CHARS)
    } else {
        start
    };
    let slice: String = chars[start..end].iter().collect();
    match (start > 0, end < chars.len()) {
        (true, true) => format!("…{slice}…"),
        (true, false) => format!("…{slice}"),
        (false, true) => format!("{slice}…"),
        (false, false) => slice,
    }
}

fn match_entries(entries: &[SearchEntry], path: &Path, q_lower: &str) -> Option<SearchMatch> {
    let mut count = 0usize;
    let mut first: Option<&SearchEntry> = None;
    for entry in entries {
        if entry.lower.contains(q_lower) {
            if first.is_none() {
                first = Some(entry);
            }
            count += 1;
        }
    }
    let hit = first?;
    let snippet = if hit.text.is_empty() {
        hit.speaker.clone()
    } else {
        make_snippet(&hit.text, q_lower)
    };
    Some(SearchMatch {
        path: path.to_string_lossy().to_string(),
        source: hit.source,
        time_sec: hit.time_sec,
        speaker: hit.speaker.clone(),
        snippet,
        count,
    })
}

fn search_recording_match(dir: &Path, path: &Path, stem: &str, q_lower: &str) -> Option<SearchMatch> {
    type SearchCache =
        std::collections::HashMap<String, ((u64, u64), (u64, u64), Vec<SearchEntry>)>;
    static CACHE: OnceLock<Mutex<SearchCache>> = OnceLock::new();

    let jp = dir.join(format!("{stem}.transcript.json"));
    let sp = dir.join(format!("{stem}.summary.md"));
    let jp_stamp = file_stamp(&jp);
    let sp_stamp = file_stamp(&sp);
    if jp_stamp.0 == 0 && sp_stamp.0 == 0 {
        return None;
    }

    let key = jp.to_string_lossy().to_string();
    let cache = CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some((j, s, entries)) = guard.get(&key) {
            if *j == jp_stamp && *s == sp_stamp {
                return match_entries(entries, path, q_lower);
            }
        }
    }

    let entries = build_search_entries(&jp, jp_stamp.0, &sp, sp_stamp.0);
    let result = match_entries(&entries, path, q_lower);
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= CACHE_LIMIT {
            guard.clear();
        }
        guard.insert(key, (jp_stamp, sp_stamp, entries));
    }
    result
}

pub(super) fn search_recordings(query: &str) -> Vec<SearchMatch> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let dir = save_dir();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let registry = crate::media_registry::load_registry();
    let mut matches = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if !is_media_ext(&ext) || registry.is_hidden(&p) {
            continue;
        }
        let stem = p
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if let Some(m) = search_recording_match(&dir, &p, &stem, &q) {
            matches.push(m);
        }
    }
    matches
}

/// Имя из заголовка `X-Filename`: только последний сегмент, без `..` и пустых имён.
pub(super) fn safe_file_name(raw: &str) -> String {
    let decoded = percent_decode(raw);
    let name = Path::new(&decoded)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let t = name.trim().to_string();
    if t.is_empty() || t == "." || t == ".." {
        format!("upload_{}.mp4", now_secs())
    } else {
        t
    }
}

pub(super) fn header_value(request: &tiny_http::Request, key: &str) -> Option<String> {
    request.headers().iter().find_map(|h| {
        let f = format!("{}", h.field);
        if f.eq_ignore_ascii_case(key) {
            Some(format!("{}", h.value))
        } else {
            None
        }
    })
}

/// Только свои: запрос с локального адреса и (если браузер его прислал)
/// с локального Origin. Закрывает CSRF из чужой вкладки и DNS-rebinding.
pub(super) fn local_request_allowed(request: &tiny_http::Request, port: u16) -> bool {
    let host_ok = header_value(request, "Host").is_some_and(|h| {
        let h = h.trim().to_ascii_lowercase();
        ["127.0.0.1", "localhost"]
            .iter()
            .any(|a| h == *a || h == format!("{a}:{port}"))
    });
    let origin_ok = header_value(request, "Origin").is_none_or(|o| {
        let o = o.trim().to_ascii_lowercase();
        ["127.0.0.1", "localhost"]
            .iter()
            .any(|a| o == format!("http://{a}:{port}"))
    });
    host_ok && origin_ok
}

pub(super) fn guess_media_type(p: &Path) -> String {
    let ext = p
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "flac" => "audio/flac",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "avi" => "video/x-msvideo",
        "m4v" => "video/x-m4v",
        _ => "application/octet-stream",
    }
    .to_string()
}

pub(super) fn parse_byte_range(range_header: &str, file_size: u64) -> Option<(u64, u64)> {
    if file_size == 0 {
        return None;
    }
    let spec = range_header.strip_prefix("bytes=")?;
    let (s, e) = spec.split_once('-')?;
    let s = s.trim();
    let e = e.trim();
    if s.is_empty() {
        // Суффиксный диапазон: последние N байт (нужно плееру для чтения moov в конце MP4).
        let suffix = e.parse::<u64>().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = file_size.saturating_sub(suffix);
        let end = file_size - 1;
        Some((start, end))
    } else {
        let start = s.parse::<u64>().ok()?;
        if start >= file_size {
            return None;
        }
        let end = if e.is_empty() {
            file_size - 1
        } else {
            e.parse::<u64>().ok()?.min(file_size - 1)
        };
        if start <= end {
            Some((start, end))
        } else {
            None
        }
    }
}

/// Браузерный `<audio>` надёжно играет только несжатый PCM WAV (8/16/24/32 бит);
/// сжатые диктофонные кодеки (IMA ADPCM, µ-law и т.п.) и float WAV вызывают `onerror`.
fn is_browser_pcm_wav(path: &Path) -> bool {
    let mut head = [0u8; 4096];
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let n = std::io::Read::read(&mut f, &mut head).unwrap_or(0);
    parse_wav_header(&head[..n])
        .is_some_and(|info| info.audio_format == 1 && matches!(info.bits, 8 | 16 | 24 | 32))
}

/// Для не-PCM WAV один раз декодирует аудио в 16-битный PCM WAV в кэше:
/// исходный файл остаётся нетронутым, а повторные `Range`-запросы отдаются с диска.
fn playable_wav_path(src: &Path) -> std::path::PathBuf {
    playable_wav_path_in(src, &crate::config::app_data_dir().join("audio_cache"))
}

fn playable_wav_path_in(src: &Path, cache_dir: &Path) -> std::path::PathBuf {
    if is_browser_pcm_wav(src) {
        return src.to_path_buf();
    }
    let meta = match std::fs::metadata(src) {
        Ok(m) => m,
        Err(_) => return src.to_path_buf(),
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(src.to_string_lossy().as_bytes());
    h.update(meta.len().to_le_bytes());
    h.update(mtime.to_le_bytes());
    let key: String = h
        .finalize()
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect();

    let cache_path = cache_dir.join(format!("{key}.wav"));
    if cache_path
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() > 44)
    {
        return cache_path;
    }

    let Ok(chans) = mr_audio::decode::decode_to_channels_16k_auto(src) else {
        return src.to_path_buf();
    };
    let frames = chans.iter().map(|c| c.len()).max().unwrap_or(0);
    if chans.is_empty() || frames == 0 || std::fs::create_dir_all(cache_dir).is_err() {
        return src.to_path_buf();
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let part = cache_dir.join(format!(".{key}.{}.{nanos}.part", std::process::id()));
    let spec = hound::WavSpec {
        channels: chans.len() as u16,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let write_res = (|| -> Result<(), hound::Error> {
        let mut w = hound::WavWriter::create(&part, spec)?;
        for f in 0..frames {
            for ch in &chans {
                let s = (ch.get(f).copied().unwrap_or(0.0).clamp(-1.0, 1.0) * 32767.0) as i16;
                w.write_sample(s)?;
            }
        }
        w.finalize()
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&part);
        return src.to_path_buf();
    }
    if std::fs::rename(&part, &cache_path).is_err() {
        let _ = std::fs::remove_file(&part);
        if !cache_path.is_file() {
            return src.to_path_buf();
        }
    }
    cache_path
}

pub(super) fn serve_audio_file(request: tiny_http::Request, url_path: &str) {
    let enc = url_path.strip_prefix("/audio/").unwrap_or("");
    let safe = safe_file_name(enc);
    let dir = match save_dir().canonicalize() {
        Ok(d) => d,
        Err(_) => save_dir(),
    };
    let cand = dir.join(&safe);
    let real = match cand.canonicalize() {
        Ok(r) => r,
        Err(_) => {
            let resp =
                tiny_http::Response::from_string("Audio file not found").with_status_code(404);
            let _ = request.respond(resp);
            return;
        }
    };
    if !real.starts_with(&dir) || !real.is_file() {
        let resp = tiny_http::Response::from_string("Audio file not found").with_status_code(404);
        let _ = request.respond(resp);
        return;
    }
    let ctype = guess_media_type(&real);
    let play_path = if ctype == "audio/wav" {
        playable_wav_path(&real)
    } else {
        real
    };
    let size = std::fs::metadata(&play_path).map(|m| m.len()).unwrap_or(0);
    let range = header_value(&request, "Range").unwrap_or_default();
    if range.starts_with("bytes=") {
        if let Some((start, end)) = parse_byte_range(&range, size) {
            let len = end - start + 1;
            let mut f = match std::fs::File::open(&play_path) {
                Ok(f) => f,
                Err(_) => {
                    let resp = tiny_http::Response::from_string("Read error").with_status_code(500);
                    let _ = request.respond(resp);
                    return;
                }
            };
            use std::io::Seek;
            if f.seek(std::io::SeekFrom::Start(start)).is_err() {
                let resp = tiny_http::Response::from_string("Read error").with_status_code(500);
                let _ = request.respond(resp);
                return;
            }
            // Стримим с диска: `bytes=0-` от видеоплеера не должен аллоцировать файл в память.
            // with_chunked_threshold(usize::MAX) предотвращает переключение tiny_http в chunked
            // и отправляет точный Content-Length, необходимый для перемотки в GStreamer/WebKitGTK.
            let reader = f.take(len);
            let resp = tiny_http::Response::new(
                206.into(),
                vec![
                    hdr(&format!("Content-Type: {ctype}")),
                    hdr(&format!("Content-Range: bytes {start}-{end}/{size}")),
                    hdr(&format!("Content-Length: {len}")),
                    hdr("Accept-Ranges: bytes"),
                ],
                reader,
                Some(len as usize),
                None,
            )
            .with_chunked_threshold(usize::MAX);
            let _ = request.respond(resp);
            return;
        } else {
            let resp = tiny_http::Response::empty(416)
                .with_header(hdr(&format!("Content-Range: bytes */{size}")))
                .with_header(hdr("Accept-Ranges: bytes"));
            let _ = request.respond(resp);
            return;
        }
    }
    match std::fs::File::open(&play_path) {
        Ok(f) => {
            // Потоковая отдача: файл не грузится в память целиком (важно для видео в гигабайты).
            // with_chunked_threshold(usize::MAX) сохраняет Content-Length вместо chunked-кодирования:
            // без явного Content-Length GStreamer/WebKitGTK считает поток неперематываемым
            // и не может найти moov-атом в конце MP4 (no 'moov' atom within the first 10 MB).
            let resp = tiny_http::Response::new(
                200.into(),
                vec![
                    hdr(&format!("Content-Type: {ctype}")),
                    hdr(&format!("Content-Length: {size}")),
                    hdr("Accept-Ranges: bytes"),
                ],
                f,
                Some(size as usize),
                None,
            )
            .with_chunked_threshold(usize::MAX);
            let _ = request.respond(resp);
        }
        Err(_) => {
            let resp = tiny_http::Response::from_string("Read error").with_status_code(500);
            let _ = request.respond(resp);
        }
    }
}

struct WavInfo {
    audio_format: u16,
    channels: u16,
    rate: u32,
    bits: u16,
    data_offset: u64,
    data_len: u64,
}

fn parse_wav_header(head: &[u8]) -> Option<WavInfo> {
    if head.len() < 12 || &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return None;
    }
    let rd16 = |b: &[u8]| u16::from_le_bytes([b[0], b[1]]);
    let rd32 = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let mut pos = 12usize;
    let mut fmt: Option<(u16, u16, u32, u16)> = None;
    let mut data: Option<(u64, u64)> = None;
    while pos + 8 <= head.len() {
        let id = &head[pos..pos + 4];
        let sz = rd32(&head[pos + 4..pos + 8]) as usize;
        let body = pos + 8;
        if id == b"fmt " && sz >= 16 && body + 16 <= head.len() {
            fmt = Some((
                rd16(&head[body..body + 2]),
                rd16(&head[body + 2..body + 4]),
                rd32(&head[body + 4..body + 8]),
                rd16(&head[body + 14..body + 16]),
            ));
        } else if id == b"data" {
            data = Some((body as u64, sz as u64));
            break;
        }
        pos = body + sz + (sz & 1); // чанки выровнены по 2 байта
    }
    let (audio_format, channels, rate, bits) = fmt?;
    let (data_offset, data_len) = data?;
    if rate == 0 || channels == 0 || bits % 8 != 0 || bits > 64 {
        return None;
    }
    Some(WavInfo {
        audio_format,
        channels,
        rate,
        bits,
        data_offset,
        data_len,
    })
}

fn wav_header_bytes(info: &WavInfo, data_bytes: u32) -> Vec<u8> {
    let block = u32::from(info.channels) * u32::from(info.bits) / 8;
    let byte_rate = info.rate * block;
    let mut h = Vec::with_capacity(44);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&info.audio_format.to_le_bytes());
    h.extend_from_slice(&info.channels.to_le_bytes());
    h.extend_from_slice(&info.rate.to_le_bytes());
    h.extend_from_slice(&byte_rate.to_le_bytes());
    // block_align в WAV — поле u16, иначе заголовок получается 46 байт и битым.
    h.extend_from_slice(&(block as u16).to_le_bytes());
    h.extend_from_slice(&info.bits.to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&data_bytes.to_le_bytes());
    h
}

/// Верхний потолок фрагмента: локальный UI, но память ответа ограничиваем.
const MAX_SNIPPET_SEC: f64 = 300.0;
/// Байтовый потолок рядом с временным: 300 с при 96 кГц/8 каналах/24 бит —
/// это ~690 МБ одной аллокации, а запросов может быть 64 параллельно.
const MAX_SNIPPET_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SNIPPET_RATE: u32 = 192_000;
const MAX_SNIPPET_CHANNELS: u16 = 8;

fn pcm16_wav_from_channels(chans: &[Vec<f32>], channel: Option<usize>) -> Option<Vec<u8>> {
    let selected: &[Vec<f32>] = match channel.filter(|&c| c < chans.len()) {
        Some(c) => &chans[c..=c],
        None => chans,
    };
    let frames = selected.iter().map(|c| c.len()).max().unwrap_or(0);
    if selected.is_empty() || selected.len() > MAX_SNIPPET_CHANNELS as usize || frames == 0 {
        return None;
    }
    let out_ch = selected.len() as u16;
    let data_bytes = frames as u64 * u64::from(out_ch) * 2;
    if data_bytes > MAX_SNIPPET_BYTES || data_bytes > u32::MAX as u64 {
        return None;
    }
    let info = WavInfo {
        audio_format: 1,
        channels: out_ch,
        rate: 16_000,
        bits: 16,
        data_offset: 44,
        data_len: data_bytes,
    };
    let mut body = wav_header_bytes(&info, data_bytes as u32);
    body.reserve(data_bytes as usize);
    for f in 0..frames {
        for ch in selected {
            let sample = (ch.get(f).copied().unwrap_or(0.0).clamp(-1.0, 1.0) * 32767.0) as i16;
            body.extend_from_slice(&sample.to_le_bytes());
        }
    }
    Some(body)
}

fn wav_byte_snippet(path: &Path, start: f64, end: f64, channel: Option<usize>) -> Option<Vec<u8>> {
    let mut file = std::fs::File::open(path).ok()?;
    use std::io::{Read, Seek, SeekFrom};
    let mut head = vec![0u8; 4096];
    let got = file.read(&mut head).unwrap_or(0);
    head.truncate(got);
    let info = parse_wav_header(&head)?;
    let channel = channel.filter(|ch| *ch < info.channels as usize);
    if info.rate > MAX_SNIPPET_RATE || info.channels > MAX_SNIPPET_CHANNELS {
        return None;
    }
    let file_len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let data_available = info.data_len.min(file_len.saturating_sub(info.data_offset));
    let block = u64::from(info.channels) * u64::from(info.bits) / 8;
    let frames = data_available / block.max(1);
    let first = ((start * info.rate as f64).floor() as u64).min(frames);
    let last =
        (((end - start).min(MAX_SNIPPET_SEC) * info.rate as f64).ceil() as u64 + first).min(frames);
    if last <= first {
        return None;
    }
    let n_bytes = (last - first) * block;
    if n_bytes > MAX_SNIPPET_BYTES {
        return None;
    }
    file.seek(SeekFrom::Start(info.data_offset + first * block))
        .ok()?;
    let mut pcm = vec![0u8; n_bytes as usize];
    file.read_exact(&mut pcm).ok()?;
    match channel {
        Some(ch) => mono_channel_snippet(&info, &pcm, ch),
        None => {
            let mut b = wav_header_bytes(&info, n_bytes as u32);
            b.extend_from_slice(&pcm);
            Some(b)
        }
    }
}

/// Общая нарезка для HTTP-фрагментов и сниппетов: две реализации разъедутся на границах.
/// Для обычного WAV режет PCM байтами без декодирования, прочие контейнеры переводит в 16 кГц WAV.
pub(super) fn build_wav_snippet(
    path: &Path,
    start: f64,
    end: f64,
    channel: Option<usize>,
) -> Option<Vec<u8>> {
    if !start.is_finite()
        || !end.is_finite()
        || !(0.0..=MAX_SNIPPET_SEC).contains(&(end - start))
        || start < 0.0
        || end <= start
    {
        return None;
    }
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
    {
        if let Some(body) = wav_byte_snippet(path, start, end, channel) {
            return Some(body);
        }
        // ADPCM/сжатый WAV падает на байтовом срезе: добираем через общий декодер.
        let mut head = vec![0u8; 4096];
        if let Ok(mut f) = std::fs::File::open(path) {
            let got = f.read(&mut head).unwrap_or(0);
            head.truncate(got);
            if let Some(info) = parse_wav_header(&head) {
                if matches!(info.audio_format, 1 | 3) {
                    return None;
                }
            }
        }
    }
    let chans = mr_audio::decode::decode_range_16k_auto(path, start, end).ok()?;
    pcm16_wav_from_channels(&chans, channel)
}

/// маленький WAV, нарезанный или декодированный на сервере: браузер получает короткий
/// самодостаточный файл с нуля, без клиентской `#t=`-перемотки, которая в WebKitGTK
/// часто срывается до появления длительности MP3 и не изолирует канал.
pub(super) fn serve_media_snippet(request: tiny_http::Request, query: &str) {
    let bad = |request: tiny_http::Request, msg: &str, code: u16| {
        let resp = tiny_http::Response::from_string(msg).with_status_code(code);
        let _ = request.respond(resp);
    };
    let Some(f) = super::query_param(query, "file") else {
        bad(request, "No file specified", 400);
        return;
    };
    let start = super::query_param(query, "start")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.0);
    let end = super::query_param(query, "end")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.0);
    let channel = super::query_param(query, "channel").and_then(|v| v.parse::<usize>().ok());
    let safe = safe_file_name(&f);
    let path = save_dir().join(&safe);
    if !inside_save_dir(&path) || !path.is_file() {
        bad(request, "Audio file not found", 404);
        return;
    }
    match build_wav_snippet(&path, start, end, channel) {
        Some(body) => {
            // macOS AVFoundation требует 206 на Range, иначе роняет <audio>.
            let size = body.len() as u64;
            let range = header_value(&request, "Range").unwrap_or_default();
            if range.starts_with("bytes=") {
                if let Some((s, e)) = parse_byte_range(&range, size) {
                    let len = e - s + 1;
                    let chunk = body[s as usize..=(e as usize)].to_vec();
                    let resp = tiny_http::Response::new(
                        206.into(),
                        vec![
                            hdr("Content-Type: audio/wav"),
                            hdr(&format!("Content-Range: bytes {s}-{e}/{size}")),
                            hdr(&format!("Content-Length: {len}")),
                            hdr("Accept-Ranges: bytes"),
                        ],
                        std::io::Cursor::new(chunk),
                        Some(len as usize),
                        None,
                    )
                    .with_chunked_threshold(usize::MAX);
                    let _ = request.respond(resp);
                    return;
                }
                let resp = tiny_http::Response::empty(416)
                    .with_header(hdr(&format!("Content-Range: bytes */{size}")))
                    .with_header(hdr("Accept-Ranges: bytes"));
                let _ = request.respond(resp);
                return;
            }
            let resp = tiny_http::Response::new(
                200.into(),
                vec![
                    hdr("Content-Type: audio/wav"),
                    hdr(&format!("Content-Length: {size}")),
                    hdr("Accept-Ranges: bytes"),
                ],
                std::io::Cursor::new(body),
                Some(size as usize),
                None,
            )
            .with_chunked_threshold(usize::MAX);
            let _ = request.respond(resp);
        }
        None => bad(request, "Bad time range", 400),
    }
}

/// Моно-фрагмент выбранного канала: для split-записей фрагмент спикера не
/// должен звучать вместе с эхом другого канала. Поддерживаются PCM и float
/// WAV; размер сэмпла берётся из заголовка.
fn mono_channel_snippet(info: &WavInfo, pcm: &[u8], channel: usize) -> Option<Vec<u8>> {
    let sample_bytes = info.bits as usize / 8;
    let frame_bytes = info.channels as usize * sample_bytes;
    if sample_bytes == 0 || frame_bytes == 0 || channel >= info.channels as usize {
        return None;
    }
    let frames = pcm.len() / frame_bytes;
    if frames == 0 {
        return None;
    }
    let mut out_pcm = Vec::with_capacity(frames * sample_bytes);
    for f in 0..frames {
        let off = f * frame_bytes + channel * sample_bytes;
        out_pcm.extend_from_slice(&pcm[off..off + sample_bytes]);
    }
    let mono = WavInfo {
        audio_format: info.audio_format,
        channels: 1,
        rate: info.rate,
        bits: info.bits,
        data_offset: 44,
        data_len: out_pcm.len() as u64,
    };
    let mut body = wav_header_bytes(&mono, out_pcm.len() as u32);
    body.extend_from_slice(&out_pcm);
    Some(body)
}

fn save_dir_canon() -> PathBuf {
    save_dir().canonicalize().unwrap_or_else(|_| save_dir())
}

/// Путь обязан лежать внутри папки записей: иначе 404.
/// Файл может ещё не существовать (транскрипта нет) — тогда проверяем родителя.
/// Путь медиафайла: абсолютный — как есть, относительный — от папки записей.
/// Резолвить до проверок: иначе голое имя файла читается из CWD процесса.
pub(crate) fn resolve_media_path(raw: &str) -> std::path::PathBuf {
    let path = std::path::PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        save_dir().join(path)
    }
}

pub(crate) fn inside_save_dir(p: &Path) -> bool {
    let dir = save_dir_canon();
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        dir.join(p)
    };
    if let Ok(real) = abs.canonicalize() {
        return real == dir || real.starts_with(&dir);
    }
    match abs.parent().and_then(|par| par.canonicalize().ok()) {
        Some(rp) => rp == dir || rp.starts_with(&dir),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> WavInfo {
        WavInfo {
            audio_format: 1,
            channels: 2,
            rate: 16000,
            bits: 16,
            data_offset: 44,
            data_len: 64000,
        }
    }

    #[test]
    fn wav_header_roundtrip() {
        let i = info();
        let h = wav_header_bytes(&i, 64000);
        assert_eq!(h.len(), 44);
        let parsed = parse_wav_header(&h).expect("синтезированный заголовок обязан парситься");
        assert_eq!((parsed.channels, parsed.rate, parsed.bits), (2, 16000, 16));
        assert_eq!(parsed.data_offset, 44);
        assert_eq!(parsed.data_len, 64000);
    }

    #[test]
    fn wav_header_rejects_garbage() {
        assert!(parse_wav_header(b"").is_none());
        assert!(parse_wav_header(b"RIFX....WAVEfmt ").is_none());
    }

    #[test]
    fn snippet_channel_is_isolated_and_mono() {
        let info = info();
        let pcm: Vec<u8> = [100i16, 200, 300, 400]
            .iter()
            .flat_map(|x| x.to_le_bytes())
            .collect();
        let body = mono_channel_snippet(&info, &pcm, 0).expect("канал 0");
        let parsed = parse_wav_header(&body[..44]).expect("заголовок");
        assert_eq!(parsed.channels, 1);
        assert_eq!(parsed.data_len, 4);
        let expected = [pcm[0], pcm[1], pcm[4], pcm[5]];
        assert_eq!(&body[44..], &expected[..]);
        assert!(mono_channel_snippet(&info, &pcm, 2).is_none());
    }

    /// Потолок в байтах: 300 с при 96 кГц/8 каналах/24 бит — это ~690 МБ,
    /// поэтому фрагмент такого файла не аллоцируем вовсе.
    #[test]
    fn huge_snippet_is_rejected_without_allocation() {
        let dir = std::env::temp_dir().join(format!("mr-snip-big-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let wav = dir.join("big.wav");
        let info = WavInfo {
            audio_format: 1,
            channels: 8,
            rate: 96_000,
            bits: 24,
            data_offset: 44,
            data_len: 96_000 * 8 * 3 * 300,
        };
        let bytes = wav_header_bytes(&info, info.data_len as u32);
        std::fs::write(&wav, &bytes).unwrap();
        // Разреженный файл: 690 МБ на диске не нужны, метаданные настоящие.
        std::fs::OpenOptions::new()
            .write(true)
            .open(&wav)
            .unwrap()
            .set_len(44 + info.data_len)
            .unwrap();
        assert!(build_wav_snippet(&wav, 0.0, 300.0, None).is_none());

        let exotic = WavInfo {
            channels: 32,
            ..info
        };
        let mut header = wav_header_bytes(&exotic, 1024);
        header.resize(44 + 1024, 0);
        std::fs::write(&wav, &header).unwrap();
        assert!(build_wav_snippet(&wav, 0.0, 0.1, None).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_byte_range_rfc7233() {
        assert_eq!(parse_byte_range("bytes=0-9", 100), Some((0, 9)));
        assert_eq!(parse_byte_range("bytes=10-20", 100), Some((10, 20)));
        assert_eq!(parse_byte_range("bytes=50-200", 100), Some((50, 99)));

        assert_eq!(parse_byte_range("bytes=50-", 100), Some((50, 99)));

        assert_eq!(parse_byte_range("bytes=-20", 100), Some((80, 99)));
        assert_eq!(parse_byte_range("bytes=-150", 100), Some((0, 99)));

        assert_eq!(parse_byte_range("bytes=-0", 100), None);
        assert_eq!(parse_byte_range("bytes=100-", 100), None);
        assert_eq!(parse_byte_range("bytes=150-200", 100), None);
        assert_eq!(parse_byte_range("bytes=50-40", 100), None);
        assert_eq!(parse_byte_range("invalid", 100), None);
        assert_eq!(parse_byte_range("bytes=0-10", 0), None);
    }

    #[test]
    fn snippet_builder_cuts_mono_wav() {
        let dir = std::env::temp_dir().join(format!("mr-snip-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let wav = dir.join("s.wav");
        let zeros = vec![0.0f32; 16000 * 2];
        mr_audio::write_stereo_wav(&wav, &zeros, &zeros, 16000).unwrap();
        let body = build_wav_snippet(&wav, 0.0, 1.0, Some(0)).expect("моно-фрагмент");
        let parsed = parse_wav_header(&body[..44.min(body.len())]).expect("заголовок");
        assert_eq!(parsed.channels, 1);
        assert_eq!(parsed.data_len, 16000 * 2);
        assert_eq!(&body[0..4], b"RIFF");
        assert!(build_wav_snippet(&wav, 1.0, 1.0, None).is_none());
        assert!(build_wav_snippet(&wav, -1.0, 1.0, None).is_none());
        let mono = dir.join("m.wav");
        mr_audio::write_mono_wav(&mono, &zeros, 16000).unwrap();
        let body = build_wav_snippet(&mono, 0.0, 1.0, Some(1)).expect("фолбэк на моно");
        assert_eq!(
            parse_wav_header(&body[..44]).expect("заголовок").channels,
            1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snippet_builder_decodes_mp3_and_isolates_channel() {
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_err()
        {
            return;
        }
        let dir = std::env::temp_dir().join(format!("mr-snip-mp3-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let wav = dir.join("src.wav");
        let n = 48_000 * 3;
        let mut ch0 = vec![0.0f32; n];
        let ch1 = vec![0.005f32; n];
        for (i, s) in ch0.iter_mut().enumerate().skip(48_000 * 15 / 10) {
            *s = 0.5 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin();
        }
        mr_audio::write_stereo_wav(&wav, &ch0, &ch1, 48_000).unwrap();
        let mp3 = dir.join("sample.mp3");
        let ok = std::process::Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-y", "-i"])
            .arg(&wav)
            .args(["-c:a", "libmp3lame"])
            .arg(&mp3)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            let body = build_wav_snippet(&mp3, 1.6, 2.6, Some(0)).expect("MP3-сниппет канала 0");
            let hdr = parse_wav_header(&body[..44]).expect("WAV-заголовок");
            assert_eq!(hdr.channels, 1);
            assert_eq!(hdr.rate, 16_000);
            assert!(
                (30_000..=34_000).contains(&hdr.data_len),
                "ожидалось ~1 с @16кГц моно, получено {} байт",
                hdr.data_len
            );
            assert!(build_wav_snippet(&mp3, 20.0, 21.0, None).is_none());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_pcm_wav_is_transcoded_to_cached_pcm16_for_playback() {
        let dir = std::env::temp_dir().join(format!("mr-play-wav-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let pcm_wav = dir.join("pcm.wav");
        let samples = vec![0.25f32; 1600];
        mr_audio::write_mono_wav(&pcm_wav, &samples, 16_000).unwrap();
        assert!(is_browser_pcm_wav(&pcm_wav));
        assert_eq!(playable_wav_path(&pcm_wav), pcm_wav);

        // 32-bit IEEE float WAV (format_tag = 3): symphonia декодирует, но для <audio> конвертируем в PCM16.
        let float_wav = dir.join("float.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut w = hound::WavWriter::create(&float_wav, spec).unwrap();
        for &s in &samples {
            w.write_sample(s).unwrap();
        }
        w.finalize().unwrap();
        assert!(!is_browser_pcm_wav(&float_wav));

        let cache_dir = dir.join("audio_cache");
        let cached = playable_wav_path_in(&float_wav, &cache_dir);
        assert_ne!(cached, float_wav);
        assert!(is_browser_pcm_wav(&cached));
        // Повторный вызов возвращает тот же кэшированный файл.
        assert_eq!(playable_wav_path_in(&float_wav, &cache_dir), cached);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
