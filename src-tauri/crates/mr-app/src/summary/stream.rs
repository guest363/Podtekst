use super::backend::{BackendError, CancelToken, GenerateRequest};
use super::qa::QaBackend;
use super::sidecar;

/// Нейтральное событие потоковой генерации: Q&A и поиск по архиву
/// отображают его в свои SSE-события.
pub(super) enum StreamEvent {
    Stage { pct: u8, label: String },
    Delta(String),
    Error { code: &'static str, error: String },
}

/// Общий цикл потокового ответа для Q&A и KB: прогресс префилла, фильтрация
/// блока `think` и единый маппинг ошибок. `None` — ошибка уже отправлена.
pub(super) fn generate(
    backend: &mut QaBackend,
    req: &GenerateRequest,
    cancel: &CancelToken,
    emit: impl FnMut(StreamEvent) -> bool,
) -> Option<String> {
    let emit = std::cell::RefCell::new(emit);
    let send = |ev| (emit.borrow_mut())(ev);

    let cancel_prefill = cancel.clone();
    let mut last_pct: u8 = 0;
    let mut on_prefill = |processed: u64, total: u64| {
        if cancel_prefill.is_cancelled() {
            return;
        }
        let pct = ((processed.saturating_mul(100)) / total.max(1)).min(99) as u8;
        if pct > last_pct {
            last_pct = pct;
            if !send(StreamEvent::Stage {
                pct,
                label: format!("Читаю контекст… {pct}%"),
            }) {
                cancel_prefill.cancel();
            }
        }
    };

    let cancel_delta = cancel.clone();
    let mut think = ThinkFilter::default();
    let mut on_delta = |chunk: &str| {
        if cancel_delta.is_cancelled() {
            return;
        }
        if let Some(text) = think.push(chunk) {
            if !send(StreamEvent::Delta(text)) {
                cancel_delta.cancel();
            }
        }
    };

    match backend.generate_streaming(req, cancel, &mut on_prefill, &mut on_delta) {
        Ok(text) => Some(text),
        Err(BackendError::Cancelled) => {
            sidecar::kill_current();
            let _ = send(StreamEvent::Error {
                code: "cancelled",
                error: "Генерация остановлена.".to_string(),
            });
            None
        }
        Err(BackendError::Oom) => {
            let _ = send(StreamEvent::Error {
                code: "low_memory",
                error: "Не хватило памяти для ответа модели.".to_string(),
            });
            None
        }
        Err(err) => {
            let _ = send(StreamEvent::Error {
                code: "model_error",
                error: format!("Не удалось получить ответ модели ({err:?})."),
            });
            None
        }
    }
}

/// Страховка на случай, если модель выведет блоки рассуждений: они
/// проглатываются целиком (включая теги, разрезанные между чанками).
#[derive(Default)]
struct ThinkFilter {
    in_think: bool,
    buf: String,
    trim_next_ws: bool,
}

fn suffix_prefix_len(text: &str, tag: &str) -> usize {
    let max = text.len().min(tag.len().saturating_sub(1));
    for len in (1..=max).rev() {
        if text.is_char_boundary(text.len() - len)
            && tag
                .as_bytes()
                .starts_with(&text.as_bytes()[text.len() - len..])
        {
            return len;
        }
    }
    0
}

impl ThinkFilter {
    fn push(&mut self, chunk: &str) -> Option<String> {
        const OPEN: &str = "<think>";
        const CLOSE: &str = "</think>";

        self.buf.push_str(chunk);
        let mut out = String::new();
        loop {
            if self.in_think {
                if let Some(pos) = self.buf.find(CLOSE) {
                    self.buf.drain(..pos + CLOSE.len());
                    self.in_think = false;
                    self.trim_next_ws = true;
                    continue;
                }
                // Держим только возможный префикс `</think>`, чтобы буфер не рос бесконечно.
                let keep = suffix_prefix_len(&self.buf, CLOSE);
                let drop_len = self.buf.len() - keep;
                self.buf.drain(..drop_len);
                break;
            }
            if self.trim_next_ws {
                let trimmed = self.buf.trim_start();
                if trimmed.is_empty() {
                    self.buf.clear();
                    break;
                }
                let drop_len = self.buf.len() - trimmed.len();
                if drop_len > 0 {
                    self.buf.drain(..drop_len);
                }
                self.trim_next_ws = false;
            }
            if let Some(pos) = self.buf.find(OPEN) {
                out.push_str(&self.buf[..pos]);
                self.buf.drain(..pos + OPEN.len());
                self.in_think = true;
                continue;
            }
            let keep = suffix_prefix_len(&self.buf, OPEN);
            let emit_len = self.buf.len() - keep;
            if emit_len > 0 {
                out.push_str(&self.buf[..emit_len]);
                self.buf.drain(..emit_len);
            }
            break;
        }
        (!out.is_empty()).then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn think_filter_passes_normal_text_and_false_tag_prefix() {
        let mut filter = ThinkFilter::default();
        assert_eq!(
            filter.push("Обычный текст"),
            Some("Обычный текст".to_string())
        );
        assert_eq!(filter.push(" <"), Some(" ".to_string()));
        assert_eq!(filter.push("div>ok"), Some("<div>ok".to_string()));
    }

    #[test]
    fn think_filter_swallows_reasoning_and_keeps_surrounding_text() {
        let mut filter = ThinkFilter::default();
        assert_eq!(filter.push("Ответ"), Some("Ответ".to_string()));
        assert_eq!(filter.push(" до <think>рассуж"), Some(" до ".to_string()));
        assert_eq!(
            filter.push("даю </think>  финал"),
            Some("финал".to_string())
        );
        assert_eq!(filter.push(" ещё"), Some(" ещё".to_string()));
    }

    #[test]
    fn think_filter_handles_split_tags_across_chunks() {
        let mut filter = ThinkFilter::default();
        assert_eq!(filter.push("<th"), None);
        assert_eq!(filter.push("ink>мысли</th"), None);
        assert_eq!(filter.push("ink>  ok"), Some("ok".to_string()));
    }

    #[test]
    fn think_filter_handles_multiple_blocks_and_empty_tail() {
        let mut filter = ThinkFilter::default();
        assert_eq!(filter.push("<think>x</think>"), None);
        assert_eq!(
            filter.push("<think>1</think> <think>2</think> хвост"),
            Some("хвост".to_string())
        );
        assert_eq!(
            filter.push("a<think>3</think> b <think>4</think> c"),
            Some("ab c".to_string())
        );
        assert_eq!(filter.push("после"), Some("после".to_string()));
    }

    #[test]
    fn think_filter_holds_unclosed_block_bounded() {
        let mut filter = ThinkFilter::default();
        assert_eq!(filter.push("<think>незакрытый блок"), None);
        assert_eq!(filter.push(" продолжение</th"), None);
        assert!(filter.buf.len() < "</think>".len());
    }
}
