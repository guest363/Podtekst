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

/// Страховка на случай, если модель начнёт вывод с блока рассуждений:
/// он проглатывается целиком, хвост после закрывающего тега отдаётся дальше.
#[derive(Default)]
struct ThinkFilter {
    in_think: bool,
    buf: String,
}

impl ThinkFilter {
    fn push(&mut self, chunk: &str) -> Option<String> {
        if !self.in_think && self.buf.is_empty() && chunk.contains("<think>") {
            self.in_think = true;
        }
        if !self.in_think {
            return Some(chunk.to_string());
        }
        self.buf.push_str(chunk);
        let (_, rest) = self.buf.split_once("</think>")?;
        let tail = rest.trim_start().to_string();
        self.in_think = false;
        self.buf.clear();
        (!tail.is_empty()).then_some(tail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn think_filter_swallows_reasoning_and_keeps_tail() {
        let mut filter = ThinkFilter::default();
        assert_eq!(filter.push("Ответ"), Some("Ответ".to_string()));
        assert_eq!(filter.push(" до <think>рассуж"), None);
        assert_eq!(
            filter.push("даю </think>  финал"),
            Some("финал".to_string())
        );
        assert_eq!(filter.push(" ещё"), Some(" ещё".to_string()));
    }

    #[test]
    fn think_filter_drops_empty_tail_and_restarts_on_next_block() {
        let mut filter = ThinkFilter::default();
        assert_eq!(filter.push("<think>x</think>"), None);
        assert_eq!(
            filter.push("<think>y</think> хвост"),
            Some("хвост".to_string())
        );
        assert_eq!(filter.push("после"), Some("после".to_string()));
    }
}
