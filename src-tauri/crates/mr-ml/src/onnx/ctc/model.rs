use std::collections::HashMap;
use std::path::Path;

use super::super::accel::SessionProfile;
use super::super::features;
use super::super::session::{outputs_are_finite, OrtSession};
use super::beam::decode_ctc_beam_with_trie;
use super::greedy::{decode_ctc_greedy_rows, decode_ctc_greedy_rows_penalized, to_log_row};
use super::tokenize::{build_hotword_ids, is_char_vocab, parse_vocab_line};
use super::trie::{build_word_boundaries, HotwordTrie};
use super::{CtcHypothesis, TimedCtcHypothesis};

const HOTWORD_BONUS: f32 = 3.0;

fn hotword_bonus() -> f32 {
    static VALUE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| {
        if std::env::var("MR_HOTWORD_BENCH").as_deref() != Ok("1") {
            return HOTWORD_BONUS;
        }
        std::env::var("MR_HOTWORD_BONUS")
            .ok()
            .and_then(|raw| parse_bonus(&raw))
            .unwrap_or(HOTWORD_BONUS)
    })
}

pub(super) fn parse_bonus(raw: &str) -> Option<f32> {
    raw.trim()
        .parse::<f32>()
        .ok()
        .filter(|value| value.is_finite() && (0.0..=10.0).contains(value))
}

const BEAM_WIDTH: usize = 8;

pub struct GigaCTC {
    sess: OrtSession,
    in_feat: String,
    in_len: Option<String>,
    out_lp: String,
    vocab: Vec<String>,
    word_boundaries: Vec<bool>,
    char_mode: bool,
    blank: usize,
    hw_cache_key: Vec<String>,
    hw_cache_ids: Vec<Vec<i64>>,
    hw_trie: Option<HotwordTrie>,
}

impl GigaCTC {
    pub fn load(dir: &Path) -> Result<Self, String> {
        let mut onnx: Option<std::path::PathBuf> = None;
        for name in ["gigaam_ctc_q.onnx", "gigaam_ctc.onnx"] {
            let p = dir.join(name);
            if p.is_file() {
                onnx = Some(p);
                break;
            }
        }
        if onnx.is_none() {
            if let Ok(rd) = std::fs::read_dir(dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    let n = p
                        .file_name()
                        .map(|s| s.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    if p.is_file() && n.ends_with(".onnx") && n.contains("ctc") {
                        onnx = Some(p);
                        break;
                    }
                }
            }
        }
        let onnx = onnx
            .ok_or_else(|| "нет CTC-модели: скачайте её в «Настройки» → «Модели ИИ»".to_string())?;
        // ЗАЧЕМ: INT8-граф с динамической длиной на GPU (DirectML и CUDA) медленнее CPU
        // из-за переключения ядра по длине сегмента и даёт численный дрейф на коротких фразах.
        let sess = OrtSession::load_with_probe(&onnx, 0, SessionProfile::CpuOnly, |session| {
            let in_feat = if session.input_names.iter().any(|n| n == "features") {
                "features".to_string()
            } else {
                session
                    .input_names
                    .first()
                    .cloned()
                    .ok_or_else(|| "у CTC нет входов".to_string())?
            };
            let in_len = ["feature_lengths", "length", "feat_lengths"]
                .iter()
                .find_map(|n| session.input_names.iter().find(|x| x == n).cloned());
            let mut f32_in = HashMap::new();
            f32_in.insert(
                in_feat,
                (
                    vec![1i64, features::GIGAAM_MEL_BANDS as i64, 100],
                    vec![0.0f32; features::GIGAAM_MEL_BANDS * 100],
                ),
            );
            let mut i64_in = HashMap::new();
            if let Some(name) = in_len {
                i64_in.insert(name, (vec![1i64], vec![100i64]));
            }
            let out = session.run_mixed(f32_in, i64_in)?;
            if !outputs_are_finite(&out) {
                return Err("gigaam_ctc probe: нечисловой выход".to_string());
            }
            Ok(())
        })?;
        let in_feat = if sess.input_names.iter().any(|n| n == "features") {
            "features".to_string()
        } else {
            sess.input_names
                .first()
                .cloned()
                .ok_or_else(|| "у CTC нет входов".to_string())?
        };
        let in_len = ["feature_lengths", "length", "feat_lengths"]
            .iter()
            .find_map(|n| sess.input_names.iter().find(|x| x == n).cloned());
        let out_lp = if sess.output_names.iter().any(|n| n == "log_probs") {
            "log_probs".to_string()
        } else {
            sess.output_names
                .first()
                .cloned()
                .ok_or_else(|| "у CTC нет выходов".to_string())?
        };
        let vocab_text =
            std::fs::read_to_string(dir.join("gigaam_ctc_vocab.txt")).map_err(|e| e.to_string())?;
        let mut pairs: Vec<(usize, String)> = Vec::new();
        for line in vocab_text.lines() {
            if let Some(pair) = parse_vocab_line(line) {
                pairs.push(pair);
            }
        }
        if pairs.is_empty() {
            return Err("пустой словарь CTC".to_string());
        }
        let size = pairs.iter().map(|(id, _)| id + 1).max().unwrap_or(0);
        let mut vocab = vec![String::new(); size];
        for (id, piece) in pairs {
            vocab[id] = piece;
        }
        let blank = vocab
            .iter()
            .rposition(|p| p.contains("blk"))
            .unwrap_or_else(|| vocab.len().saturating_sub(1));
        let word_boundaries = build_word_boundaries(&vocab);
        let char_mode = is_char_vocab(&vocab);
        Ok(Self {
            sess,
            in_feat,
            in_len,
            out_lp,
            vocab,
            word_boundaries,
            char_mode,
            blank,
            hw_cache_key: Vec::new(),
            hw_cache_ids: Vec::new(),
            hw_trie: None,
        })
    }

    pub fn is_v4(&self) -> bool {
        self.char_mode
    }

    /// Мел-спектрограмма под загруженную версию CTC (`v4` без preemphasis, `v3` с 0.97).
    pub fn compute_mel(&self, samples: &[f32]) -> Vec<Vec<f32>> {
        if self.is_v4() {
            features::nemo_mel_v4(samples)
        } else {
            features::nemo_mel(samples)
        }
    }

    pub fn transcribe_segment(
        &mut self,
        samples: &[f32],
        hotwords: &[String],
    ) -> Result<CtcHypothesis, String> {
        self.transcribe_segment_timed(samples, hotwords)
            .map(|(hypothesis, _)| hypothesis)
    }

    pub fn transcribe_segment_timed(
        &mut self,
        samples: &[f32],
        hotwords: &[String],
    ) -> Result<TimedCtcHypothesis, String> {
        if samples.len() < 1600 {
            return Ok((
                CtcHypothesis {
                    text: String::new(),
                    words: Vec::new(),
                },
                Vec::new(),
            ));
        }
        let mel = self.compute_mel(samples);
        self.transcribe_mel_timed(&mel, hotwords)
    }

    pub fn transcribe_mel_timed(
        &mut self,
        mel: &[Vec<f32>],
        hotwords: &[String],
    ) -> Result<TimedCtcHypothesis, String> {
        self.transcribe_mel_timed_penalized(mel, hotwords, 0.0)
    }

    pub fn transcribe_mel_timed_penalized(
        &mut self,
        mel: &[Vec<f32>],
        hotwords: &[String],
        blank_penalty: f32,
    ) -> Result<TimedCtcHypothesis, String> {
        if mel.is_empty() {
            return Ok((
                CtcHypothesis {
                    text: String::new(),
                    words: Vec::new(),
                },
                Vec::new(),
            ));
        }
        features::ensure_mel_width(mel, features::GIGAAM_MEL_BANDS)?;
        let tf = mel.len();
        let mut flat = Vec::with_capacity(features::GIGAAM_MEL_BANDS * tf);
        for c in 0..features::GIGAAM_MEL_BANDS {
            for row in mel.iter() {
                flat.push(row[c]);
            }
        }
        let mut f32_in = HashMap::new();
        f32_in.insert(self.in_feat.clone(), (vec![1i64, 64, tf as i64], flat));
        let mut i64_in = HashMap::new();
        if let Some(name) = &self.in_len {
            i64_in.insert(name.clone(), (vec![1i64], vec![tf as i64]));
        }
        let out = self.sess.run_mixed(f32_in, i64_in)?;
        let (shape, data) = out
            .get(&self.out_lp)
            .ok_or_else(|| "нет выхода CTC".to_string())?;
        let v = self.vocab.len();
        let mut frames: Vec<Vec<f32>> =
            if shape.len() == 3 && shape[0] == 1 && shape[2] as usize == v {
                let te = shape[1] as usize;
                (0..te).map(|t| data[t * v..(t + 1) * v].to_vec()).collect()
            } else if shape.len() == 2 && shape[1] as usize == v {
                let te = shape[0] as usize;
                (0..te).map(|t| data[t * v..(t + 1) * v].to_vec()).collect()
            } else if shape.len() == 3 && shape[0] == 1 && shape[1] as usize == v {
                let te = shape[2] as usize;
                (0..te)
                    .map(|t| (0..v).map(|k| data[k * te + t]).collect())
                    .collect()
            } else {
                return Err(format!("странный выход CTC: {shape:?}"));
            };
        if frames.is_empty() {
            return Ok((
                CtcHypothesis {
                    text: String::new(),
                    words: Vec::new(),
                },
                Vec::new(),
            ));
        }
        for row in &mut frames {
            *row = to_log_row(row);
        }
        if hotwords != self.hw_cache_key.as_slice() {
            let (hw_ids, skipped) = build_hotword_ids(hotwords, &self.vocab);
            if skipped > 0 {
                // Сами термины — пользовательские данные: логируем только счётчик.
                log::warn!(
                    target: "asr",
                    skipped,
                    applied = hw_ids.len();
                    "ev=asr.ctc.hotwords_skipped"
                );
            }
            self.hw_cache_key = hotwords.to_vec();
            self.hw_trie = (!hw_ids.is_empty()).then(|| HotwordTrie::build(&hw_ids));
            self.hw_cache_ids = hw_ids;
        }
        // Без хотвордов CTC поставляет только уверенность и таймкоды слов:
        // жадный декодер даёт их напрямую без beam-перебора и выравнивания.
        let (hypothesis, spans) = if blank_penalty > 0.0 {
            decode_ctc_greedy_rows_penalized(&frames, &self.vocab, self.blank, blank_penalty)
        } else if self.hw_cache_ids.is_empty() {
            decode_ctc_greedy_rows(&frames, &self.vocab, self.blank)
        } else {
            decode_ctc_beam_with_trie(
                &frames,
                &self.vocab,
                self.blank,
                BEAM_WIDTH,
                &self.hw_cache_ids,
                hotword_bonus(),
                &self.word_boundaries,
                self.char_mode,
                self.hw_trie.as_ref(),
            )
        };
        let duration_sec = mel.len() as f64 * 160.0 / 16000.0;
        let frame_sec = duration_sec / frames.len() as f64;
        let times = spans
            .into_iter()
            .map(|span| {
                span.map(|(start, end)| {
                    (
                        (start as f64 * frame_sec).min(duration_sec),
                        ((end + 1) as f64 * frame_sec).min(duration_sec),
                    )
                })
            })
            .collect();
        Ok((hypothesis, times))
    }
}
