<script lang="ts">
import { onDestroy, onMount } from 'svelte'
import type { SummarySettings } from '../lib/api'
import { errText, isRecord } from '../lib/guards.ts'
import { statusBadge } from '../lib/settings.svelte.ts'
import {
  cancelSummaryGpu,
  installSummaryGpu,
  loadSummarySettings,
  refreshSummaryGpu,
  removeSummaryGpu,
  saveSummarySettings,
  summaryModelPct,
  summaryRerankerPct,
  summaryState,
} from '../lib/summary.svelte.ts'
import { summaryErrorText } from '../lib/summary-ui.ts'
import { fmtBytes, loadSystem, system } from '../lib/system.svelte.ts'
import { toast, toastConfirm } from '../lib/toast.svelte.ts'
import { downloadModel } from '../lib/transcript.svelte.ts'

let loading = $state(false)
let saving = $state(false)
let queuedPatch = $state<Partial<SummarySettings> | null>(null)
let error = $state('')

const settings = $derived(summaryState.settings)
const model = $derived(summaryState.model)
const modelPct = $derived(summaryModelPct())
const reranker = $derived(summaryState.reranker)
const rerankerPct = $derived(summaryRerankerPct())
const gpu = $derived(summaryState.gpu)
const gpuEnabled = $derived(settings?.gpu !== 'off')
const detail = $derived(settings?.detail ?? 'normal')

const gb = (bytes?: number | null): string =>
  bytes ? (bytes / 1073741824).toFixed(1).replace('.', ',') : ''
const gib = (mb?: number | null): string => (mb ? (mb / 1024).toFixed(1).replace('.', ',') : '…')
const mbText = (bytes?: number | null): string =>
  bytes ? `${Math.round(bytes / 1048576)} МБ` : '…'

const modelSizeGb = $derived(gb(model?.total_size_bytes) || '…')
const rerankerSizeMb = $derived(mbText(reranker?.total_size_bytes))
const ramGib = $derived(gib(model?.ram_mb))

const detailInfo = $derived.by(() => {
  switch (detail) {
    case 'short':
      return {
        title: 'Кратко:',
        desc: 'только суть — 2–3 главных решения и ключевые задачи (~1 мин чтения).',
      }
    case 'long':
      return {
        title: 'Полный протокол:',
        desc: 'подробный контекст каждого вопроса, позиции участников и цитаты (~5–7 мин чтения).',
      }
    default:
      return {
        title: 'Обычно:',
        desc: 'ход встречи, задачи с ответственными и принятые решения (~2–3 мин чтения).',
      }
  }
})

const modelBadge = $derived(
  modelPct !== null
    ? statusBadge('info', `Скачивание ${modelPct}%`)
    : model?.needs_reinstall
      ? statusBadge('warn', 'Нужна переустановка')
      : model?.has_update
        ? statusBadge('warn', 'Есть обновление')
        : model?.is_installed
          ? statusBadge('ok', 'Готов')
          : statusBadge('info', `${modelSizeGb} ГБ`),
)

const rerankerBadge = $derived(
  rerankerPct !== null
    ? statusBadge('info', `Скачивание ${rerankerPct}%`)
    : reranker?.needs_reinstall
      ? statusBadge('warn', 'Нужна переустановка')
      : reranker?.has_update
        ? statusBadge('warn', 'Есть обновление')
        : reranker?.is_installed
          ? statusBadge('ok', 'Готов')
          : statusBadge('info', rerankerSizeMb),
)

const gpuBadge = $derived.by(() => {
  if (!gpu) return statusBadge('info', 'Проверка…')
  if (gpu.installing) return statusBadge('info', `Установка ${gpu.pct}%`)
  if (gpu.bundled) return statusBadge('ok', 'Встроено')
  if (gpu.has_update) return statusBadge('warn', 'Есть обновление')
  if (gpu.installed) return statusBadge('ok', 'Готов')
  return statusBadge('info', fmtBytes(gpu.compressed_bytes) || 'Опционально')
})

const reload = async (): Promise<void> => {
  loading = true
  error = ''
  try {
    await loadSummarySettings()
    if (summaryState.gpu?.installing) startGpuPoll()
  } catch (e) {
    error = `Не удалось загрузить настройки итогов: ${errText(e)}`
  } finally {
    loading = false
  }
}

let gpuPoll: ReturnType<typeof setTimeout> | null = null
let gpuPollActive = false
let gpuPollFails = 0

const stopGpuPoll = (): void => {
  if (gpuPoll) clearTimeout(gpuPoll)
  gpuPoll = null
  gpuPollActive = false
}

const startGpuPoll = (): void => {
  stopGpuPoll()
  gpuPollActive = true
  gpuPollFails = 0
  const tick = async (): Promise<void> => {
    if (!gpuPollActive) return
    try {
      await refreshSummaryGpu()
      gpuPollFails = 0
    } catch {
      // Три подряд неудачи — установка недоступна: опрос не должен крутиться вечно.
      if (++gpuPollFails >= 3) {
        stopGpuPoll()
        return
      }
    }
    if (!gpuPollActive || !summaryState.gpu?.installing) {
      stopGpuPoll()
      return
    }
    // Следующий тик только после ответа, чтобы не наслаивать запросы при медленном бэкенде.
    gpuPoll = setTimeout(() => void tick(), 500)
  }
  gpuPoll = setTimeout(() => void tick(), 500)
}

$effect(() => {
  if (summaryState.gpu?.installing && !gpuPollActive) {
    startGpuPoll()
  }
})

onMount(() => {
  void reload()
  if (!system.snapshot) void loadSystem()
})

onDestroy(stopGpuPoll)

const installGpu = async (): Promise<void> => {
  if (!gpu || gpu.installing) return
  error = ''
  try {
    await installSummaryGpu()
    startGpuPoll()
  } catch (e) {
    const code = isRecord(e) && typeof e.code === 'string' ? e.code : 'gpu_internal'
    error = summaryErrorText(code, errText(e))
    toast(error, 'error')
    await refreshSummaryGpu().catch(() => {})
  }
}

const cancelGpu = async (): Promise<void> => {
  try {
    await cancelSummaryGpu()
  } catch (e) {
    toast(`Не удалось отменить скачивание: ${errText(e)}`, 'error')
  }
}

const removeGpu = async (): Promise<void> => {
  try {
    await removeSummaryGpu()
    toast('GPU-пакет удалён. Итоги работают на CPU.')
  } catch (e) {
    const code = isRecord(e) && typeof e.code === 'string' ? e.code : 'gpu_remove_failed'
    toast(summaryErrorText(code, errText(e)), 'error')
  }
}

const confirmRemoveGpu = (): void => {
  toastConfirm(
    'Удалить ускорение GPU? Итоги продолжат работать на CPU.',
    'Удалить',
    () => void removeGpu(),
  )
}

const toggleGpu = (): void => {
  void save({ gpu: gpuEnabled ? 'off' : 'auto' })
}

const save = async (patch: Partial<SummarySettings>): Promise<void> => {
  // Второй клик в том же кадре не теряем: запоминаем последний патч до завершения сохранения.
  if (saving) {
    queuedPatch = queuedPatch ? { ...queuedPatch, ...patch } : patch
    return
  }
  saving = true
  error = ''
  try {
    await saveSummarySettings(patch)
  } catch (e) {
    error = `Не удалось сохранить: ${errText(e)}`
    toast(error, 'error')
    await reload()
  } finally {
    saving = false
    const next = queuedPatch
    queuedPatch = null
    if (next) void save(next)
  }
}

const download = async (): Promise<void> => {
  if (!model || modelPct !== null) return
  const ok = await downloadModel(model)
  if (ok) {
    if (reranker && !reranker.is_installed && rerankerPct === null) {
      void downloadModel(reranker).then((rerankOk) => {
        if (rerankOk) void reload()
      })
    }
    await reload()
  }
}

const downloadReranker = async (): Promise<void> => {
  if (!reranker || rerankerPct !== null) return
  const ok = await downloadModel(reranker)
  if (ok) await reload()
}
</script>

<div class="summary-section-wrap" aria-label="ИИ-итоги встречи">
  <div class="summary-head">
    <span class="summary-section-title">3. ИИ-итоги встречи</span>
    <span class="help-text">
      Шаблон определяется автоматически · требуется ≈{ramGib} ГиБ ОЗУ
    </span>
  </div>

  {#if loading && !settings}
    <div class="help-text">Загружаю настройки итогов…</div>
  {:else if error && !settings}
    <div class="summary-settings-error" role="alert">
      <span>{error}</span>
      <button class="btn-secondary btn-sm" onclick={() => void reload()}>Повторить</button>
    </div>
  {:else}
    <div class="item-list">
      <div class="item-row">
        <div class="item-main">
          <div class="item-title-line">
            <span class="rec-name">{model?.title || 'Модель итогов'}</span>
            <span class="tag-pill">Генерация итогов</span>
          </div>
          <span class="rec-meta">
            {modelSizeGb} ГБ · локальная LLM (UD-Q4_K_XL)
            {#if model?.license_url}
              · <a class="summary-link" href={model.license_url} target="_blank" rel="noopener noreferrer">
                {model.license || 'Лицензия'}
              </a>
            {/if}
            {#if model?.source_url}
              · <a class="summary-link" href={model.source_url} target="_blank" rel="noopener noreferrer">
                Источник весов
              </a>
            {/if}
          </span>
          {#if modelPct !== null}
            <div
              class="vu-track progress-track"
              role="progressbar"
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={modelPct}
              aria-label="Скачивание модели итогов"
            >
              <div class="vu-bar" style={`width: ${modelPct}%`}></div>
            </div>
          {/if}
        </div>
        <div class="rec-actions">
          {@html modelBadge}
          {#if modelPct === null}
            {#if !model?.is_installed}
              <button class="btn-secondary btn-sm" disabled={!model} onclick={() => void download()}>
                Скачать
              </button>
            {:else if model?.needs_reinstall || model?.has_update}
              <button class="btn-primary btn-sm" onclick={() => void download()}>
                {model.has_update ? 'Обновить' : 'Переустановить'}
              </button>
            {/if}
          {/if}
        </div>
      </div>

      {#if reranker}
        <div class="item-row">
          <div class="item-main">
            <div class="item-title-line">
              <span class="rec-name">{reranker.title || 'Реранкер итогов'}</span>
              <span class="tag-pill">Сверка с репликами</span>
            </div>
            <span class="rec-meta">
              {rerankerSizeMb} · отбор главного и привязка тезисов к таймкодам
              {#if reranker.license_url}
                · <a class="summary-link" href={reranker.license_url} target="_blank" rel="noopener noreferrer">
                  {reranker.license || 'Лицензия'}
                </a>
              {/if}
              {#if reranker.source_url}
                · <a class="summary-link" href={reranker.source_url} target="_blank" rel="noopener noreferrer">
                  Источник весов
                </a>
              {/if}
            </span>
            {#if rerankerPct !== null}
              <div
                class="vu-track progress-track"
                role="progressbar"
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={rerankerPct}
                aria-label="Скачивание модели реранкера итогов"
              >
                <div class="vu-bar" style={`width: ${rerankerPct}%`}></div>
              </div>
            {/if}
          </div>
          <div class="rec-actions">
            {@html rerankerBadge}
            {#if rerankerPct === null}
              {#if !reranker.is_installed}
                <button class="btn-secondary btn-sm" onclick={() => void downloadReranker()}>
                  Скачать
                </button>
              {:else if reranker.needs_reinstall || reranker.has_update}
                <button class="btn-primary btn-sm" onclick={() => void downloadReranker()}>
                  {reranker.has_update ? 'Обновить' : 'Переустановить'}
                </button>
              {/if}
            {/if}
          </div>
        </div>
      {/if}

      {#if gpu?.supported}
        <div class="item-row">
          <div class="item-main">
            <div class="item-title-line">
              <span class="rec-name">{gpu.title || 'Ускорение GPU'}</span>
              <span class="tag-pill">Ускорение итогов</span>
            </div>
            <span class="rec-meta">
              {gpu.description || 'Ускоряет итоги на видеокартах Intel, AMD и NVIDIA. Без него всё работает на CPU.'}
              {#if gpu.device}
                · {gpu.device}{gpu.installed_bytes ? ` (${fmtBytes(gpu.installed_bytes)})` : ''}
              {/if}
              {#if gpu.license_url}
                · <a class="summary-link" href={gpu.license_url} target="_blank" rel="noopener noreferrer">
                  {gpu.license || 'Лицензия'}
                </a>
              {/if}
            </span>
            {#if gpu.installed && !gpu.bundled && !gpu.device}
              <div class="help-text summary-settings-warn">
                Vulkan-устройство не найдено. Итоги продолжат работать на CPU.
              </div>
            {/if}
            {#if gpu.error && !gpu.installing}
              <div class="summary-settings-error" role="alert">
                <span>{gpu.error}</span>
                {#if !gpu.installed}
                  <button class="btn-secondary btn-sm" onclick={() => void installGpu()}>
                    Повторить
                  </button>
                {/if}
              </div>
            {/if}
            {#if gpu.installing}
              <div
                class="vu-track progress-track"
                role="progressbar"
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={gpu.pct}
                aria-label="Установка ускорения GPU"
              >
                <div class="vu-bar" style={`width: ${gpu.pct}%`}></div>
              </div>
              <div class="help-text" role="status">{gpu.stage || 'Установка…'} {gpu.pct}%</div>
            {/if}
          </div>
          <div class="rec-actions">
            {@html gpuBadge}
            {#if gpu.installing}
              <button class="btn-secondary btn-sm" onclick={() => void cancelGpu()}>Отменить</button>
            {:else if gpu.installed}
              {#if gpu.has_update}
                <button
                  class="btn-primary btn-sm"
                  disabled={summaryState.generating}
                  onclick={() => void installGpu()}
                >
                  Обновить
                </button>
              {/if}
              {#if !gpu.bundled}
                <button
                  class="btn-secondary btn-sm"
                  disabled={summaryState.generating}
                  onclick={confirmRemoveGpu}
                >
                  Удалить
                </button>
              {/if}
            {:else if !gpu.bundled}
              <button
                class="btn-secondary btn-sm"
                disabled={gpu.installing || !gpu.supported || summaryState.generating}
                onclick={() => void installGpu()}
              >
                Скачать
              </button>
            {/if}
          </div>
        </div>
      {/if}

      <div class="summary-inline-settings">
        <div class="row-between">
          <span class="rec-name">Подробность итогов</span>
          <div class="seg-bar summary-detail-seg" role="group" aria-label="Подробность итогов">
            <button
              class="seg-item {detail === 'short' ? 'active' : ''}"
              disabled={saving}
              onclick={() => void save({ detail: 'short' })}
            >
              Кратко
            </button>
            <button
              class="seg-item {detail === 'normal' ? 'active' : ''}"
              disabled={saving}
              onclick={() => void save({ detail: 'normal' })}
            >
              Обычно
            </button>
            <button
              class="seg-item {detail === 'long' ? 'active' : ''}"
              disabled={saving}
              onclick={() => void save({ detail: 'long' })}
            >
              Подробно
            </button>
          </div>
        </div>
        <div class="help-text">
          <strong>{detailInfo.title}</strong> {detailInfo.desc}
        </div>
        {#if gpu?.installed && !gpu.has_update}
          <div class="row-between summary-gpu-row">
            <label class="setting-check">
              <input
                type="checkbox"
                checked={gpuEnabled}
                disabled={saving}
                onchange={toggleGpu}
              />
              <span class="setting-switch" aria-hidden="true"></span>
              <span>Использовать GPU, если доступен</span>
            </label>
            <span class="help-text">При ошибке переключится на CPU</span>
          </div>
        {/if}
      </div>
    </div>

    {#if error}
      <div class="summary-settings-error" role="alert">
        <span>{error}</span>
        <button class="btn-secondary btn-sm" onclick={() => void reload()}>Повторить</button>
      </div>
    {/if}
  {/if}
</div>

<style>
  .summary-section-wrap {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .summary-head {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    gap: 8px 12px;
    flex-wrap: wrap;
    margin-top: 2px;
  }
  .summary-section-title {
    font-size: 13px;
    font-weight: 700;
    color: var(--text-primary);
  }
  .summary-link {
    font-size: 12px;
    color: var(--accent-blue);
    text-decoration: underline;
    text-underline-offset: 2px;
  }
  .summary-link:hover {
    color: var(--text-primary);
  }
  .summary-inline-settings {
    border-top: 1px solid var(--border-card);
    background: #fff;
    padding: 12px 14px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .summary-detail-seg {
    min-width: 260px;
  }
  .summary-detail-seg .seg-item {
    padding: 6px 12px;
    font-size: 12px;
  }
  .summary-gpu-row {
    padding-top: 8px;
    border-top: 1px solid var(--border-soft);
  }
  .summary-gpu-row .setting-check {
    padding-top: 0;
  }
  .summary-settings-error {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
    border: 1px solid rgba(212, 43, 43, 0.25);
    border-radius: var(--radius-inner);
    padding: 8px 10px;
    font-size: 12.5px;
    color: var(--accent-rec);
    margin-top: 4px;
  }
  .summary-settings-warn {
    color: var(--accent-amber);
  }
  @media (max-width: 640px) {
    .summary-detail-seg {
      width: 100%;
    }
  }
</style>
