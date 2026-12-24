use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use mr_summarize::Transcript;

const SUMMARY_CHUNK_MAX_CHARS: usize = 1_800;
pub(super) const SUMMARY_CHUNK_HEADER: &str = "[Итоги встречи]";

const MEDIA_EXTS: &[&str] = &[
    "wav", "mp3", "m4a", "ogg", "flac", "aac", "opus", "mp4", "mkv", "mov", "avi", "webm", "m4v",
];

pub(super) struct ScannedMeeting {
    pub(super) file: String,
    pub(super) transcript_path: PathBuf,
    pub(super) mtime_sec: i64,
    pub(super) size_bytes: i64,
    pub(super) summary_path: PathBuf,
    pub(super) summary_mtime_sec: i64,
    pub(super) summary_size_bytes: i64,
    pub(super) title: String,
    pub(super) date: String,
}

pub(super) fn file_stamp(path: &Path) -> (i64, i64) {
    let Ok(meta) = std::fs::metadata(path) else {
        return (0, 0);
    };
    if !meta.is_file() {
        return (0, 0);
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0);
    (mtime, meta.len() as i64)
}

pub(super) fn scan_transcripts() -> Vec<ScannedMeeting> {
    let root = crate::config::save_dir();
    let registry = crate::media_registry::load_registry();
    let mut out = Vec::new();
    walk_transcripts(&root, &root, 0, &registry, &mut out);
    out
}

fn resolve_media_for_stem(parent: &Path, stem: &str) -> Option<PathBuf> {
    if let Some(found) = MEDIA_EXTS
        .iter()
        .map(|ext| parent.join(format!("{stem}.{ext}")))
        .find(|p| p.is_file())
    {
        return Some(found);
    }
    // Case-insensitive fallback на Linux (например, `.MP3`, `.WAV`, `.M4A`).
    let entries = std::fs::read_dir(parent).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let Some(s) = p.file_stem().and_then(|v| v.to_str()) else {
            continue;
        };
        if s != stem {
            continue;
        }
        let Some(ext) = p.extension().and_then(|v| v.to_str()) else {
            continue;
        };
        if MEDIA_EXTS.iter().any(|m| ext.eq_ignore_ascii_case(m)) {
            return Some(p);
        }
    }
    None
}

fn walk_transcripts(
    root: &Path,
    dir: &Path,
    depth: usize,
    registry: &crate::media_registry::Registry,
    out: &mut Vec<ScannedMeeting>,
) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            if crate::config::inside_save_dir(&path) {
                walk_transcripts(root, &path, depth + 1, registry, out);
            }
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".transcript.json") else {
            continue;
        };
        if !crate::config::inside_save_dir(&path) {
            continue;
        }
        let parent = path.parent().unwrap_or(root);
        let media_path = resolve_media_for_stem(parent, stem)
            .unwrap_or_else(|| parent.join(format!("{stem}.wav")));
        if registry.is_hidden(&media_path) {
            continue;
        }
        let file = media_path
            .strip_prefix(root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| format!("{stem}.wav"));
        let mtime_sec = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
            .unwrap_or(0);
        let size_bytes = meta.len() as i64;
        let date = chrono::DateTime::from_timestamp(mtime_sec / 1_000_000_000, 0)
            .map(|dt| {
                chrono::DateTime::<chrono::Local>::from(dt)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default();
        let title = stem.to_string();
        let summary_path = parent.join(format!("{stem}.summary.json"));
        let (summary_mtime_sec, summary_size_bytes) = file_stamp(&summary_path);
        out.push(ScannedMeeting {
            file,
            transcript_path: path,
            mtime_sec,
            size_bytes,
            summary_path,
            summary_mtime_sec,
            summary_size_bytes,
            title,
            date,
        });
    }
}

pub(super) fn read_summary_chunk(
    summary_path: &Path,
    transcript: &Transcript,
) -> Option<(String, Vec<String>)> {
    let raw = std::fs::read_to_string(summary_path).ok()?;
    let artifact = mr_summarize::artifact::parse_artifact(&raw).ok()?;
    format_summary_chunk(&artifact, transcript)
}

fn format_summary_chunk(
    artifact: &mr_summarize::artifact::SummaryArtifact,
    transcript: &Transcript,
) -> Option<(String, Vec<String>)> {
    let mut out = String::from(SUMMARY_CHUNK_HEADER);
    let mut speakers: Vec<String> = Vec::new();
    for u in &transcript.utterances {
        let spk = u.speaker.trim();
        if !spk.is_empty() && !speakers.iter().any(|s| s == spk) {
            speakers.push(spk.to_string());
        }
    }
    let mut pushed_any = false;
    'sections: for sec in &artifact.summary.sections {
        let items: Vec<String> = sec
            .items
            .iter()
            .filter_map(|item| {
                let text = item.text.trim();
                if text.is_empty() {
                    return None;
                }
                let mut line = format!("- {text}");
                if let Some(task) = &item.task {
                    if let Some(assignee) = task
                        .assignee
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if !speakers.iter().any(|s| s == assignee) {
                            speakers.push(assignee.to_string());
                        }
                        line.push_str(&format!(" ({assignee})"));
                    }
                    if let Some(deadline) = task
                        .deadline
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        line.push_str(&format!(" [срок: {deadline}]"));
                    }
                }
                Some(line)
            })
            .collect();
        if items.is_empty() {
            continue;
        }
        let title = sec.title.trim();
        if !title.is_empty() {
            let need = out.chars().count() + title.chars().count() + 2;
            if pushed_any && need >= SUMMARY_CHUNK_MAX_CHARS {
                break;
            }
            out.push('\n');
            out.push_str(title);
            out.push(':');
        }
        for line in items {
            let need = out.chars().count() + line.chars().count() + 1;
            if need > SUMMARY_CHUNK_MAX_CHARS {
                if !pushed_any {
                    let room = SUMMARY_CHUNK_MAX_CHARS.saturating_sub(out.chars().count() + 1);
                    if room > 0 {
                        out.push('\n');
                        out.extend(line.chars().take(room));
                        pushed_any = true;
                    }
                }
                break 'sections;
            }
            out.push('\n');
            out.push_str(&line);
            pushed_any = true;
        }
    }
    pushed_any.then_some((out, speakers))
}
