//! Whisper large-v3-turbo (ONNX, квантованный) — мультиязычный fallback.
//! Протокол проверен живым прогоном (encoder + merged-decoder с KV-кэшем):
//! * encoder: `input_features` [1, 128, 3000] → `last_hidden_state` [1, 1500, 1280]
//! * decoder step 0: prompt [sot, lang, transcribe, notimestamps], `use_cache_branch=false`,
//!   пустые past (decoder: [1,20,0,64], encoder: [1,20,Tenc,64])
//! * шаги 1..N: только последний токен, `use_cache_branch=true`,
//!   past = present-выходы предыдущего шага; стоп — `<|endoftext|>`.

use std::collections::HashMap;
use std::path::Path;

use super::accel::{detected_accel, ExecutionProviderKind, SessionProfile};
use super::features::whisper_mel;
use super::onnx_patch::patch_matmul_u8_to_s8;
use super::session::{outputs_are_finite, NamedTensors, OrtSession};

struct WhisperDecoder {
    dec: OrtSession,
    ids_input: String,
    state_input: String,
    cache_input: String,
    past_present: Vec<(String, String, bool)>,
    bpe: Gpt2Bpe,
    lang_tokens: Vec<i64>,
    sot: i64,
    eot: i64,
    no_timestamps: i64,
}

pub struct Whisper {
    enc: OrtSession,
    enc_input: String,
    enc_output: String,
    dec: WhisperDecoder,
    last_stats: WhisperStats,
}

pub struct WhisperEncoded {
    pub states: Vec<f32>,
    pub t_enc: i64,
    pub enc_ms: f64,
}

/// Время последнего `transcribe_segment*`: энкодер (с мел) и цикл декодера.
#[derive(Debug, Clone, Copy, Default)]
pub struct WhisperStats {
    pub enc_ms: f64,
    pub dec_ms: f64,
    pub steps: usize,
}

// Энкодер Whisper (GEMM 128x3000) масштабируется до 12 потоков: −13.5% по замерам на 20-поточном CPU.
fn encoder_threads(logical_cpus: usize) -> usize {
    ((logical_cpus * 3) / 5).clamp(2, 12)
}

// На многопоточных CPU `enc + dec <= logical_cpus`, что не душит декодер
// и не переподписывает ядра во время конвейерного перекрытия.
fn decoder_threads(logical_cpus: usize) -> usize {
    match logical_cpus {
        0..=7 => 1,
        8..=11 => 2,
        _ => 4,
    }
}

fn load_cpu_patched(
    path: &Path,
    intra_threads: usize,
    patch: fn(&[u8]) -> Option<Vec<u8>>,
) -> Result<OrtSession, String> {
    let raw = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if let Some(patched) = patch(&raw) {
        // Оригинальные сотни мегабайт освобождаются до разбора графа в ORT.
        drop(raw);
        OrtSession::load_from_memory(&patched, path, intra_threads, SessionProfile::CpuOnly)
    } else {
        OrtSession::load_from_memory(&raw, path, intra_threads, SessionProfile::CpuOnly)
    }
}

impl Whisper {
    pub fn load(dir: &Path) -> Result<Self, String> {
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let enc_threads = encoder_threads(cpus);
        let dec_threads = decoder_threads(cpus);
        let enc_path = dir.join("whisper_enc_q.onnx");
        let dec_path = dir.join("whisper_dec_merged_q.onnx");
        let cuda_candidate = detected_accel()
            .candidates(SessionProfile::CudaPreferred)
            .first()
            .copied()
            == Some(ExecutionProviderKind::Cuda);

        let (enc, dec) = std::thread::scope(|scope| {
            let enc = scope.spawn(|| {
                if cuda_candidate {
                    // shortcut: DirectML для quantized Whisper не замерялся, перевести на GpuPreferred после замера
                    OrtSession::load_with_probe(
                        &enc_path,
                        enc_threads,
                        SessionProfile::CudaPreferred,
                        |session| {
                            let input_name = pick(
                                &session.input_names,
                                &["input_features", "audio_features", "mel"],
                            )?;
                            let mut enc_in = HashMap::new();
                            enc_in.insert(
                                input_name,
                                (vec![1i64, 128, 3000], vec![0.0f32; 128 * 3000]),
                            );
                            let out = session.run_f32(enc_in)?;
                            if !outputs_are_finite(&out) {
                                return Err("whisper_enc probe: нечисловой выход".to_string());
                            }
                            Ok(())
                        },
                    )
                } else {
                    load_cpu_patched(&enc_path, enc_threads, patch_matmul_u8_to_s8)
                }
            });
            let dec = scope.spawn(|| {
                OrtSession::load_with_profile(&dec_path, dec_threads, SessionProfile::CpuOnly)
            });
            (
                enc.join()
                    .unwrap_or_else(|_| Err("Whisper: загрузка энкодера упала".to_string())),
                dec.join()
                    .unwrap_or_else(|_| Err("Whisper: загрузка декодера упала".to_string())),
            )
        });
        let enc = enc?;
        let dec = dec?;
        let enc_input = pick(
            &enc.input_names,
            &["input_features", "audio_features", "mel"],
        )?;
        let enc_output = pick(
            &enc.output_names,
            &["last_hidden_state", "encoder_last_hidden_state"],
        )?;
        let ids_input = pick(
            &dec.input_names,
            &["input_ids", "tokens", "decoder_input_ids"],
        )?;
        let state_input = dec
            .input_names
            .iter()
            .find(|n| **n != ids_input && !n.starts_with("past_") && **n != "use_cache_branch")
            .cloned()
            .unwrap_or_else(|| "encoder_hidden_states".to_string());
        let cache_input = dec
            .input_names
            .iter()
            .find(|n| *n == "use_cache_branch" || *n == "use_cache")
            .cloned()
            .unwrap_or_else(|| "use_cache_branch".to_string());
        let mut past_names: Vec<String> = dec
            .input_names
            .iter()
            .filter(|n| n.starts_with("past_key_values"))
            .cloned()
            .collect();
        past_names.sort();
        let mut present_names: Vec<String> = dec
            .output_names
            .iter()
            .filter(|n| n.starts_with("present"))
            .cloned()
            .collect();
        present_names.sort();
        if past_names.is_empty() || present_names.is_empty() {
            return Err("whisper-decoder без KV-кэша не поддерживается".to_string());
        }
        let past_present: Vec<(String, String, bool)> = past_names
            .into_iter()
            .map(|past| {
                let is_dec = past.contains(".decoder.");
                let present = past.replacen("past_key_values", "present", 1);
                (past, present, is_dec)
            })
            .collect();

        let tok_text = std::fs::read_to_string(dir.join("whisper_tokenizer.json"))
            .map_err(|e| format!("tokenizer.json: {e}"))?;
        let bpe = Gpt2Bpe::parse(&tok_text)?;
        let lang_tokens = bpe.language_tokens();
        let sot = bpe.special("<|startoftranscript|>")?;
        let eot = bpe.special("<|endoftext|>")?;
        let no_timestamps = bpe.special("<|notimestamps|>")?;
        Ok(Self {
            enc,
            enc_input,
            enc_output,
            dec: WhisperDecoder {
                dec,
                ids_input,
                state_input,
                cache_input,
                past_present,
                bpe,
                lang_tokens,
                sot,
                eot,
                no_timestamps,
            },
            last_stats: WhisperStats::default(),
        })
    }

    pub fn last_stats(&self) -> WhisperStats {
        self.last_stats
    }

    pub fn provider(&self) -> ExecutionProviderKind {
        self.enc.provider()
    }

    pub fn transcribe_segment(
        &mut self,
        samples: &[f32],
        language: &str,
    ) -> Result<String, String> {
        self.transcribe_segment_with_prompt(samples, language, None)
    }

    pub fn encode_segment(&mut self, samples_16k: &[f32]) -> Result<WhisperEncoded, String> {
        let encoded = encode_with(
            &mut self.enc,
            &self.enc_input,
            &self.enc_output,
            samples_16k,
        )?;
        self.last_stats = WhisperStats {
            enc_ms: encoded.enc_ms,
            dec_ms: 0.0,
            steps: 0,
        };
        Ok(encoded)
    }

    pub fn decode_encoded(
        &mut self,
        encoded: &WhisperEncoded,
        language: &str,
        prompt: Option<&str>,
    ) -> Result<String, String> {
        match self.dec.decode(encoded, language, prompt) {
            Ok((text, dec_ms, steps)) => {
                self.last_stats = WhisperStats {
                    enc_ms: encoded.enc_ms,
                    dec_ms,
                    steps,
                };
                Ok(text)
            }
            Err(err) => {
                self.last_stats = WhisperStats {
                    enc_ms: encoded.enc_ms,
                    dec_ms: 0.0,
                    steps: 0,
                };
                Err(err)
            }
        }
    }

    pub fn encode_and_decode(
        &mut self,
        next_samples: &[f32],
        prev_encoded: &WhisperEncoded,
        prev_lang: &str,
        prev_prompt: Option<&str>,
    ) -> (Result<WhisperEncoded, String>, Result<String, String>) {
        let Self {
            enc,
            enc_input,
            enc_output,
            dec,
            last_stats,
        } = self;
        let enc_in = enc_input.as_str();
        let enc_out = enc_output.as_str();
        let (enc_res, dec_res) = std::thread::scope(|scope| {
            let enc_handle = scope.spawn(|| encode_with(enc, enc_in, enc_out, next_samples));
            let dec_res = dec.decode(prev_encoded, prev_lang, prev_prompt);
            let enc_res = enc_handle
                .join()
                .unwrap_or_else(|_| Err("Whisper: поток энкодера упал".to_string()));
            (enc_res, dec_res)
        });
        let dec_text = match dec_res {
            Ok((text, dec_ms, steps)) => {
                *last_stats = WhisperStats {
                    enc_ms: prev_encoded.enc_ms,
                    dec_ms,
                    steps,
                };
                Ok(text)
            }
            Err(err) => {
                *last_stats = WhisperStats {
                    enc_ms: prev_encoded.enc_ms,
                    dec_ms: 0.0,
                    steps: 0,
                };
                Err(err)
            }
        };
        (enc_res, dec_text)
    }

    pub fn transcribe_segment_with_prompt(
        &mut self,
        samples: &[f32],
        language: &str,
        prompt: Option<&str>,
    ) -> Result<String, String> {
        self.last_stats = WhisperStats::default();
        let encoded = self.encode_segment(samples)?;
        self.decode_encoded(&encoded, language, prompt)
    }
}

fn encode_with(
    enc: &mut OrtSession,
    enc_input: &str,
    enc_output: &str,
    samples_16k: &[f32],
) -> Result<WhisperEncoded, String> {
    let enc_started = std::time::Instant::now();
    if samples_16k.len() < 1600 {
        return Ok(WhisperEncoded {
            states: Vec::new(),
            t_enc: 0,
            enc_ms: 0.0,
        });
    }
    // 30-секундное окно (длинные сегменты нарезает вызывающий код)
    let win = &samples_16k[..samples_16k.len().min(16000 * 30)];
    let mel = whisper_mel(win);
    if mel.is_empty() {
        return Ok(WhisperEncoded {
            states: Vec::new(),
            t_enc: 0,
            enc_ms: 0.0,
        });
    }
    const N_FRAMES: usize = 3000;
    const N_MELS: usize = 128;
    // Ноль в нормализованной мел-шкале Whisper — это шум 10^-4, а не
    // тишина: 26 секунд такого «шума» провоцируют догадки в хвосте.
    let mut flat = vec![whisper_silence_floor(&mel); N_MELS * N_FRAMES];
    for (t, row) in mel.iter().take(N_FRAMES).enumerate() {
        for c in 0..N_MELS.min(row.len()) {
            flat[c * N_FRAMES + t] = row[c];
        }
    }
    let mut enc_in = HashMap::new();
    enc_in.insert(
        enc_input.to_string(),
        (vec![1i64, N_MELS as i64, N_FRAMES as i64], flat),
    );
    let mut enc_out = enc.run_f32(enc_in)?;
    let (enc_shape, enc_states) = enc_out
        .remove(enc_output)
        .ok_or_else(|| "нет выхода whisper-encoder".to_string())?;
    let t_enc = if enc_shape.len() >= 2 {
        enc_shape[enc_shape.len() - 2]
    } else {
        0
    };
    if t_enc <= 0 || enc_states.is_empty() {
        return Err("пустые состояния whisper-encoder".to_string());
    }
    Ok(WhisperEncoded {
        states: enc_states,
        t_enc,
        enc_ms: enc_started.elapsed().as_secs_f64() * 1000.0,
    })
}

impl WhisperDecoder {
    fn decode(
        &mut self,
        encoded: &WhisperEncoded,
        language: &str,
        prompt: Option<&str>,
    ) -> Result<(String, f64, usize), String> {
        if encoded.t_enc <= 0 || encoded.states.is_empty() {
            return Ok((String::new(), 0.0, 0));
        }
        let dec_started = std::time::Instant::now();
        let t_enc = encoded.t_enc;
        let enc_states = encoded.states.as_slice();

        const MAX_PROMPT_TOKENS: usize = 224;
        let transcribe = self.bpe.special("<|transcribe|>")?;
        let lang_norm = language.trim().to_ascii_lowercase();
        let lang_id = if lang_norm.is_empty() || lang_norm == "auto" {
            self.detect_language(enc_states, t_enc)?
        } else {
            Some(self.bpe.special(&format!("<|{lang_norm}|>"))?)
        };
        let mut tokens = Vec::new();
        if let Some(text) = prompt.map(str::trim).filter(|s| !s.is_empty()) {
            if let Ok(sot_prev) = self.bpe.special("<|startofprev|>") {
                let prompt_ids = self.bpe.encode_prompt_bounded(text, MAX_PROMPT_TOKENS);
                if !prompt_ids.is_empty() {
                    tokens.push(sot_prev);
                    tokens.extend(prompt_ids);
                }
            }
        }
        tokens.push(self.sot);
        if let Some(id) = lang_id {
            tokens.push(id);
        }
        tokens.push(transcribe);
        tokens.push(self.no_timestamps);
        let prompt_len = tokens.len();
        let mut kv_cache: NamedTensors = HashMap::with_capacity(self.past_present.len());
        // Контракт модели: 448 позиций на prompt + генерацию (max_target_positions
        // Whisper). На 448-й прошлой позиции merged-декодер отдаёт пустой тензор
        // и падает на Reshape позиционных эмбеддингов.
        const MAX_TOKENS: usize = 448;
        let max_steps = MAX_TOKENS.saturating_sub(prompt_len);
        let mut steps = 0usize;

        for step in 0..max_steps {
            steps = step + 1;
            let first = step == 0;
            let ids: &[i64] = if first {
                &tokens
            } else {
                &tokens[tokens.len() - 1..]
            };
            let t_ids = ids.len();
            let logits = self.dec_step(enc_states, ids, &mut kv_cache, first, t_enc)?;
            let vocab = logits.len() / t_ids;
            let last = &logits[(t_ids - 1) * vocab..t_ids * vocab];
            let next = argmax(last) as i64;
            if next == self.eot {
                break;
            }
            tokens.push(next);
            if has_token_loop(&tokens[prompt_len..]) {
                break;
            }
        }
        let dec_ms = dec_started.elapsed().as_secs_f64() * 1000.0;
        let body = if tokens.len() > prompt_len {
            &tokens[prompt_len..]
        } else {
            &[]
        };
        Ok((self.bpe.decode(body), dec_ms, steps))
    }

    /// Контракт Whisper: при автоопределении язык берётся с первого шага по `[sot]`,
    /// иначе `<|transcribe|>` на позиции языка уводит декодер вне распределения обучения.
    fn detect_language(&mut self, enc_states: &[f32], t_enc: i64) -> Result<Option<i64>, String> {
        if self.lang_tokens.is_empty() {
            return Ok(None);
        }
        let mut scratch = HashMap::new();
        let logits = self.dec_step(enc_states, &[self.sot], &mut scratch, true, t_enc)?;
        let best = self
            .lang_tokens
            .iter()
            .copied()
            .filter_map(|id| logits.get(id as usize).map(|&score| (id, score)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| id);
        Ok(best)
    }

    fn dec_step(
        &mut self,
        enc_states: &[f32],
        ids: &[i64],
        kv_cache: &mut NamedTensors,
        first: bool,
        t_enc: i64,
    ) -> Result<Vec<f32>, String> {
        // past: decoder — пустые [1,20,0,64] на первом шаге, иначе из кэша;
        // encoder — нули [1,20,Tenc,64] на первом шаге, иначе из кэша.
        // Все значения передаются срезами: копирование KV-кэша на каждом
        // шаге было основной стоимостью декодера.
        let zeros_len = (20 * t_enc * 64) as usize;
        let zeros = first.then(|| vec![0.0f32; zeros_len]);
        let mut f32_all: Vec<(&str, Vec<i64>, &[f32])> =
            Vec::with_capacity(1 + self.past_present.len());
        f32_all.push((self.state_input.as_str(), vec![1, t_enc, 1280], enc_states));
        for (past, present, is_dec) in &self.past_present {
            if *is_dec {
                if first {
                    f32_all.push((past.as_str(), vec![1, 20, 0, 64], &[]));
                } else if let Some(v) = kv_cache.get(present) {
                    f32_all.push((past.as_str(), v.0.clone(), v.1.as_slice()));
                } else {
                    return Err(format!("нет кэша для {past}"));
                }
            } else if first {
                f32_all.push((
                    past.as_str(),
                    vec![1, 20, t_enc, 64],
                    zeros.as_deref().unwrap_or(&[]),
                ));
            } else if let Some(v) = kv_cache.get(present) {
                f32_all.push((past.as_str(), v.0.clone(), v.1.as_slice()));
            } else {
                return Err(format!("нет кэша для {past}"));
            }
        }
        let t_ids = ids.len() as i64;
        let cache_branch = [!first];
        let mut out = self.dec.run_mixed_views(
            f32_all,
            vec![(self.ids_input.as_str(), vec![1, t_ids], ids)],
            vec![(self.cache_input.as_str(), vec![1], cache_branch.as_slice())],
        )?;
        // В cache-ветке merged-декодер отдаёт present encoder пустым:
        // состояния энкодера не меняются, и их нельзя затирать.
        for (_, present, _) in &self.past_present {
            if let Some(val) = out.remove(present) {
                if !val.1.is_empty() {
                    kv_cache.insert(present.clone(), val);
                }
            }
        }
        let (_, logits) = out
            .remove("logits")
            .ok_or_else(|| "нет логитов".to_string())?;
        Ok(logits)
    }
}

fn has_token_loop(generated: &[i64]) -> bool {
    // Порог выше `metrics_look_like_loop`, чтобы живые повторы не обрывались,
    // а повтор без промпта и отбрасывание петли срабатывали до 444 шагов.
    let n = generated.len();
    if n >= 16 && generated[n - 16..].iter().all(|&t| t == generated[n - 1]) {
        return true;
    }
    const CYCLE_REPEATS: usize = 10;
    for period in 2..=8 {
        if n >= period * CYCLE_REPEATS {
            let tail = &generated[n - period..];
            if (1..CYCLE_REPEATS).all(|k| &generated[n - (k + 1) * period..n - k * period] == tail)
            {
                return true;
            }
        }
    }
    false
}

/// Контракт `whisper_mel`: тишина — `global_max - 8 дБ`, затем `(x + 4) / 4`.
fn whisper_silence_floor(mel: &[Vec<f32>]) -> f32 {
    let max = mel
        .iter()
        .flatten()
        .copied()
        .fold(f32::NEG_INFINITY, f32::max);
    ((-10.0f32).max(max * 4.0 - 12.0) + 4.0) / 4.0
}

fn pick(names: &[String], cands: &[&str]) -> Result<String, String> {
    cands
        .iter()
        .find(|c| names.iter().any(|n| n == *c))
        .map(|s| s.to_string())
        .or_else(|| names.first().cloned())
        .ok_or_else(|| "у модели нет входов".to_string())
}

fn argmax(v: &[f32]) -> usize {
    let mut best = 0;
    for (i, &x) in v.iter().enumerate().skip(1) {
        if x > v[best] {
            best = i;
        }
    }
    best
}

/// GPT-2 byte-level BPE (как в Whisper): кодек `token ↔ id`, слияния и спецтокены `<|...|>`.
pub struct Gpt2Bpe {
    id_to_token: Vec<String>,
    token_to_id: HashMap<String, i64>,
    merges: HashMap<(String, String), usize>,
    special: HashMap<String, i64>,
    byte_map: HashMap<char, u8>,
    byte_to_char: [char; 256],
}

pub(crate) fn gpt2_byte_tables() -> (HashMap<char, u8>, [char; 256]) {
    let mut bs: Vec<u32> = (0x21..=0x7E).collect();
    bs.extend(0xA1..=0xAC);
    bs.extend(0xAE..=0xFF);
    let mut cs = bs.clone();
    let mut n = 0u32;
    for b in 0..256u32 {
        if !bs.contains(&b) {
            bs.push(b);
            cs.push(0x100 + n);
            n += 1;
        }
    }
    let mut char_to_byte = HashMap::with_capacity(256);
    let mut byte_to_char = ['\0'; 256];
    for (b, c) in bs.iter().zip(&cs) {
        if let Some(ch) = char::from_u32(*c) {
            char_to_byte.insert(ch, *b as u8);
            byte_to_char[*b as usize] = ch;
        }
    }
    (char_to_byte, byte_to_char)
}

fn match_contraction(rest: &str) -> Option<usize> {
    const CONTRS: [&str; 7] = ["'s", "'t", "'re", "'ve", "'m", "'ll", "'d"];
    CONTRS
        .iter()
        .find(|pfx| rest.starts_with(*pfx))
        .map(|pfx| pfx.len())
}

fn match_prefixed_run(rest: &str, pred: fn(char) -> bool) -> Option<usize> {
    let (space_len, body) = match rest.strip_prefix(' ') {
        Some(after) => (1, after),
        None => (0, rest),
    };
    let mut chars = body.chars();
    let first = chars.next()?;
    if !pred(first) {
        return None;
    }
    let mut consumed = first.len_utf8();
    for ch in chars {
        if pred(ch) {
            consumed += ch.len_utf8();
        } else {
            break;
        }
    }
    Some(space_len + consumed)
}

fn match_spaces(rest: &str) -> Option<usize> {
    let mut ws_len = 0usize;
    let mut ws_count = 0usize;
    let mut prev_ws_len = 0usize;
    for ch in rest.chars() {
        if ch.is_whitespace() {
            prev_ws_len = ws_len;
            ws_len += ch.len_utf8();
            ws_count += 1;
        } else {
            break;
        }
    }
    if ws_len == 0 {
        return None;
    }
    if ws_len < rest.len() && ws_count > 1 {
        Some(prev_ws_len)
    } else {
        Some(ws_len)
    }
}

pub(crate) fn gpt2_pretokenize(text: &str) -> Vec<&str> {
    let mut chunks = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let end = match_contraction(rest)
            .or_else(|| match_prefixed_run(rest, char::is_alphabetic))
            .or_else(|| match_prefixed_run(rest, char::is_numeric))
            .or_else(|| match_prefixed_run(rest, |c| !c.is_whitespace() && !c.is_alphanumeric()))
            .or_else(|| match_spaces(rest))
            .unwrap_or_else(|| rest.chars().next().map(char::len_utf8).unwrap_or(1));
        chunks.push(&text[i..i + end]);
        i += end;
    }
    chunks
}

impl Gpt2Bpe {
    pub fn parse(tokenizer_json: &str) -> Result<Self, String> {
        let v: serde_json::Value =
            serde_json::from_str(tokenizer_json).map_err(|e| format!("tokenizer.json: {e}"))?;
        let model = v.get("model").ok_or("нет model в tokenizer.json")?;
        let vocab = model
            .get("vocab")
            .and_then(|x| x.as_object())
            .ok_or("нет vocab")?;
        let mut max_id = 0usize;
        for id in vocab.values().filter_map(|x| x.as_u64()) {
            max_id = max_id.max(id as usize);
        }
        let mut id_to_token = vec![String::new(); max_id + 1];
        let mut token_to_id = HashMap::with_capacity(vocab.len());
        for (tok, id) in vocab {
            if let Some(i) = id.as_u64() {
                id_to_token[i as usize] = tok.clone();
                token_to_id.insert(tok.clone(), i as i64);
            }
        }
        let mut merges = HashMap::new();
        if let Some(arr) = model.get("merges").and_then(|x| x.as_array()) {
            for (rank, entry) in arr.iter().enumerate() {
                if let Some((a, b)) = entry.as_str().and_then(|s| s.split_once(' ')) {
                    merges.insert((a.to_string(), b.to_string()), rank);
                } else if let Some(pair) = entry.as_array() {
                    if let (Some(a), Some(b)) = (
                        pair.first().and_then(|x| x.as_str()),
                        pair.get(1).and_then(|x| x.as_str()),
                    ) {
                        merges.insert((a.to_string(), b.to_string()), rank);
                    }
                }
            }
        }
        let mut special = HashMap::new();
        if let Some(added) = v.get("added_tokens").and_then(|x| x.as_array()) {
            for t in added {
                let (Some(content), Some(id)) = (
                    t.get("content").and_then(|x| x.as_str()),
                    t.get("id").and_then(|x| x.as_i64()),
                ) else {
                    continue;
                };
                special.insert(content.to_string(), id);
                let i = id as usize;
                if i >= id_to_token.len() {
                    id_to_token.resize(i + 1, String::new());
                }
                id_to_token[i] = content.to_string();
            }
        }
        let (byte_map, byte_to_char) = gpt2_byte_tables();
        Ok(Self {
            id_to_token,
            token_to_id,
            merges,
            special,
            byte_map,
            byte_to_char,
        })
    }

    pub fn special(&self, tok: &str) -> Result<i64, String> {
        self.special
            .get(tok)
            .copied()
            .ok_or_else(|| format!("нет спецтокена {tok}"))
    }

    pub fn language_tokens(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self
            .special
            .iter()
            .filter_map(|(tok, &id)| {
                let code = tok.strip_prefix("<|")?.strip_suffix("|>")?;
                let ok =
                    (2..=3).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_lowercase());
                ok.then_some(id)
            })
            .collect();
        ids.sort_unstable();
        ids
    }

    pub fn encode(&self, text: &str) -> Vec<i64> {
        let mut out = Vec::new();
        for chunk in gpt2_pretokenize(text) {
            let mut word: Vec<String> = chunk
                .as_bytes()
                .iter()
                .map(|&b| self.byte_to_char[b as usize].to_string())
                .collect();
            if word.len() > 1 && !self.merges.is_empty() {
                loop {
                    let mut best_rank = usize::MAX;
                    let mut best_pair: Option<(String, String)> = None;
                    for pair in word.windows(2) {
                        let key = (pair[0].clone(), pair[1].clone());
                        if let Some(&rank) = self.merges.get(&key) {
                            if rank < best_rank {
                                best_rank = rank;
                                best_pair = Some(key);
                            }
                        }
                    }
                    let Some((a, b)) = best_pair else {
                        break;
                    };
                    let merged = format!("{a}{b}");
                    let mut next = Vec::with_capacity(word.len());
                    let mut idx = 0;
                    while idx < word.len() {
                        if idx + 1 < word.len() && word[idx] == a && word[idx + 1] == b {
                            next.push(merged.clone());
                            idx += 2;
                        } else {
                            next.push(word[idx].clone());
                            idx += 1;
                        }
                    }
                    word = next;
                    if word.len() < 2 {
                        break;
                    }
                }
            }
            for tok in word {
                if let Some(&id) = self.token_to_id.get(&tok) {
                    out.push(id);
                }
            }
        }
        out
    }

    fn encode_prompt_bounded(&self, text: &str, max_tokens: usize) -> Vec<i64> {
        if max_tokens == 0 {
            return Vec::new();
        }
        // Ведущий пробел — контракт Whisper ByteLevel BPE для первого слова подсказки.
        let mut ids = self.encode(&format!(" {text}"));
        if ids.len() <= max_tokens {
            return ids;
        }
        // Запас под точку на границе списка удерживает декодер от зацикливания.
        let dot = self.token_to_id.get(".").copied();
        let limit = if dot.is_some() {
            max_tokens - 1
        } else {
            max_tokens
        };
        ids.truncate(limit);
        if let Some(comma) = self.token_to_id.get(",").copied() {
            if let Some(last_comma) = ids.iter().rposition(|&id| id == comma) {
                if last_comma > 0 {
                    ids.truncate(last_comma);
                }
            }
        }
        if let Some(dot) = dot {
            if ids.last().copied() != Some(dot) {
                ids.push(dot);
            }
        }
        ids
    }

    pub fn decode(&self, ids: &[i64]) -> String {
        let mut bytes: Vec<u8> = Vec::new();
        for &id in ids {
            let tok = self
                .id_to_token
                .get(id as usize)
                .map(|s| s.as_str())
                .unwrap_or("");
            if tok.is_empty() || (tok.starts_with("<|") && tok.ends_with("|>")) {
                continue;
            }
            if let Some(hex) = tok.strip_prefix("<0x").and_then(|s| s.strip_suffix('>')) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    bytes.push(b);
                    continue;
                }
            }
            for ch in tok.chars() {
                // GPT-2 byte-level mapping: 'Ġ' (U+0120) = пробел 0x20, остальные —
                // через обратную таблицу (U+0100.. = управляющие/непечатные байты).
                let cp = ch as u32;
                if cp == 0x0120 {
                    bytes.push(b' ');
                } else if let Some(&b) = self.byte_map.get(&ch) {
                    bytes.push(b);
                } else {
                    bytes.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
                }
            }
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mini_tokenizer() -> String {
        serde_json::json!({
            "model": {"vocab": {"hello": 31373, "Ġ": 220, "world": 995}},
            "added_tokens": [
                {"content": "<|startoftranscript|>", "id": 50258},
                {"content": "<|endoftext|>", "id": 50257},
                {"content": "<|transcribe|>", "id": 50359},
                {"content": "<|notimestamps|>", "id": 50363},
                {"content": "<|ru|>", "id": 50263}
            ]
        })
        .to_string()
    }

    #[test]
    fn padding_uses_silence_level_not_zero() {
        let tone: Vec<f32> = (0..16000 * 2)
            .map(|i| (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 16000.0).sin() as f32)
            .collect();
        let mut thirty = tone.clone();
        thirty.resize(16000 * 30, 0.0);
        let full = whisper_mel(&thirty);
        let expected = full[full.len() - 1][0];
        let actual = whisper_silence_floor(&whisper_mel(&tone));
        assert!(
            (actual - expected).abs() < 1e-4,
            "тишина {actual}, хвост 30 с {expected}"
        );
    }

    #[test]
    fn gpt2_bpe_roundtrips_specials_and_merges() {
        let bpe = Gpt2Bpe::parse(&mini_tokenizer()).unwrap();
        assert_eq!(bpe.special("<|startoftranscript|>").unwrap(), 50258);
        assert_eq!(bpe.decode(&[220, 31373]), "hello");
        assert_eq!(bpe.decode(&[50258, 220, 995, 50257]), "world");
        assert!(bpe.special("<|xx|>").is_err());
        assert_eq!(bpe.language_tokens(), vec![50263]);

        let tok_json = serde_json::json!({
            "model": {
                "vocab": {
                    "Ġ": 1, "a": 2, "b": 3, "c": 4, "d": 5, ",": 6,
                    "Ġa": 7, "bc": 8, "Ġabc": 9, "Ġb": 10, ".": 11
                },
                "merges": ["Ġ a", "b c", "Ġa bc", "Ġ b"]
            },
            "added_tokens": [{"content": "<|startofprev|>", "id": 50362}]
        })
        .to_string();
        let bpe = Gpt2Bpe::parse(&tok_json).unwrap();
        assert_eq!(bpe.special("<|startofprev|>").unwrap(), 50362);
        let ids = bpe.encode(" abc, bd");
        assert_eq!(ids, vec![9, 6, 10, 5]);
        assert_eq!(bpe.decode(&ids), "abc, bd");
        let bounded = bpe.encode_prompt_bounded("abc, bd, abc.", 5);
        assert!(bounded.len() <= 5);
        assert_eq!(bpe.decode(&bounded), "abc.");
        let bounded6 = bpe.encode_prompt_bounded("abc, bd, abc.", 6);
        assert!(bounded6.len() <= 6);
        assert_eq!(bpe.decode(&bounded6), "abc, bd.");
        assert_eq!(
            gpt2_pretokenize("don't  test!"),
            vec!["don", "'t", " ", " test", "!"]
        );
    }

    #[test]
    fn loop_guard_detects_long_runs_and_cycles() {
        // Обычные разговорные повторы не должны обрываться.
        assert!(!has_token_loop(&[7; 8]));
        assert!(!has_token_loop(&[1, 2].repeat(4)));
        // Затяжное зацикливание (16 подряд или 10 циклов) останавливает декодер.
        assert!(has_token_loop(&[7; 16]));
        let mut cycled = vec![10];
        cycled.extend([1, 2, 3].repeat(10));
        assert!(has_token_loop(&cycled));
    }
}
