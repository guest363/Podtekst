# mr-ml - AGENTS.md

Крейт локального машинного обучения и диаризации на базе ONNX Runtime (`CUDA` → `DirectML` → `CoreML` → `CPU`).

## 1. Архитектура и строгие инварианты

- **Формат аудио:** все модели и алгоритмы принимают строго **16 000 Гц, 1 канал (моно), f32 [-1.0..1.0]**. Ресемплинг и преобразование каналов выполняются в `mr-audio` до передачи в `mr-ml`.
- **Изоляция математики от файловой системы:** модули инференса и кластеризации не обращаются к диску напрямую. Они принимают срезы памяти `&[f32]` или тензоры и возвращают типизированные структуры.
- **Потокобезопасность:** вызовы инференса `ort::Session` запускаются в пуле блокирующих задач (`tokio::task::spawn_blocking`), чтобы не блокировать асинхронный планировщик Tokio.
- **Память и аллокации:** на горячем пути VAD и извлечения признаков используются предварительно выделенные буферы (`ndarray`).
- **Размерность отпечатков:** голосовые эмбеддинги ERes2NetV2 строго **192-мерные**, с обязательной L2-нормализацией (длина вектора равна 1.0).
- **Профили ускорения (`SessionProfile`):** единый порядок EP `CUDA` → `DirectML` → `CoreML` → `CPU` с `OnceLock`-детектом GPU/DLL (`MIN_VRAM_BYTES = 1.5 GiB`, исключение software/CPU-устройств) и синтетическим `probe` до отката на CPU. Калибровка: `GpuPreferred` — `ERes2NetV2`; `CudaPreferred` — `PyAnnote`, `Whisper enc` (на DirectML медленнее CPU или без замера); `CpuOnly` — `Silero VAD`, `GigaAM enc/dec/joint`, `GigaCTC` (INT8 с динамической длиной на GPU медленнее CPU и дрейфует), `Whisper dec`.

## 2. Ключевые файлы

- `src/lib.rs` - фасад крейта, публичные структуры диаризации и сегментации.
- `src/cluster.rs` - взвешенный average linkage (UPGMA) через nearest-neighbor chain O(n²), cannot-link ограничения, плоская матрица расстояний, auto-k по максимальному разрыву в высотах слияний, финальный merge кластеров по косинусу центроидов и силуэт-оценка фрагментов.
- `src/onnx/accel/{mod,platform}.rs` - однократный preflight ускорителей и библиотек (`DXGI` + `LoadLibraryW` на Windows, `libcuda.so.1` + CUDA 13 `.so` через `dlopen` на Linux, `CoreML::is_available` на macOS), выбор адаптера и лимит VRAM для CUDA.
- `src/onnx/session.rs` - `OrtSession` с профилями `SessionProfile`, по-сессионной проверкой EP (`memory_pattern = false` для DirectML, `Heuristic` + `memory_limit` для CUDA), синтетическим `probe` и безопасным откатом на CPU.
- `src/onnx/vad.rs` - детектор речи Silero VAD v6.3 с сохранением скрытого состояния (state) между окнами 32 мс и pre-roll 64 сэмпла (4 мс).
- `src/onnx/rnnt.rs` - акустическая модель GigaAM-v4 e2e RNNT (Zapformer + `rnnt_advance`, с обратной совместимостью с GigaAM-v3).
- `src/onnx/ctc.rs` - второй проход GigaAM-v4 e2e CTC (Zapformer, посимвольный словарь `" "` / `nemo_mel_v4`, с обратной совместимостью с BPE GigaAM-v3) для словаря терминов, уверенности и таймкодов слов.
- `src/onnx/whisper.rs` - мультиязычный ASR Whisper large-v3-turbo.
- `src/onnx/onnx_patch.rs` - однопроходный патч MatMulInteger (U8U8 → U8S8) для ускорения энкодера Whisper на CPU.
- `src/onnx/embed.rs` - модель ERes2NetV2 (3D-Speaker) для извлечения 192-мерных отпечатков; батчевый инференс до 8 окон одинаковой длины без паддинга и warmup сессии при загрузке.
- `src/onnx/segmentation.rs` - PyAnnote 3.0 Powerset: окна 10 с с шагом 2 с, VAD-гейт тишины, батчинг при динамической оси, маски перекрытий и локальные метки спикеров.
- `src/onnx/features.rs` - вычисление 80-полосных лог-мел спектрограмм; in-place смешанное БПФ с переиспользуемыми буферами.
- `src/onnx/unigram.rs` - адаптер SentencePiece Unigram поверх локальной библиотеки `tokenizers` (`tokenizer.json` без сети, до 8192 токенов).
- `src/onnx/tokenizer.rs` - автодетект `Unigram` / `BPE` из `frida_tokenizer.json` / `tokenizer.json` (ByteLevel + Metaspace) через `tokenizers`; crate подключается только с фичей `onnx`.
- `src/onnx/text_embedder.rs` - ONNX-эмбеддер (`TextEmbedder`: `frida_int8.onnx` / `model_int8.onnx`, CLS-пулинг, L2, авто-префиксы FRIDA `search_query:` / `search_document:`).
- `src/onnx/reranker.rs` - локальный кросс-энкодер `BgeReranker` (`bge-reranker-v2-m3` INT8, CPU-сессия, батчинг по 4 пары с сортировкой по длине: 16 пар давали пики RSS ~28 ГиБ).
- `src/dictionary.rs` - чистая пост-замена пар `услышано => термин` для текста без CTC.

## 3. Состояние и известные ограничения (не «чинить» без задачи)

- **Whisper greedy search:** декодер Whisper использует жадный поиск (`greedy`). Поиск по лучу (`beam search`) отключен осознанно, чтобы экономить оперативную память на CPU. Не переписывать на beam search без отдельной задачи.
- **Однопоточный joint GigaAM:** джойнер оперирует матрицами малого размера, где затраты на синхронизацию потоков превышают выигрыш в скорости.

## 4. Локальная верификация

```bash
# Быстрые юнит-тесты и тесты математики кластеризации (без моделей)
cargo test -p mr-ml --lib

# Строгая проверка clippy
cargo clippy -p mr-ml --all-targets --locked -- -D warnings

# Проверка инференса на реальных моделях (требует скачанных моделей и WAV)
cargo test -p mr-ml --features onnx --test onnx_real -- --nocapture
```
