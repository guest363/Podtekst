<script lang="ts">
import { tick } from 'svelte'
import {
  cancelSensitive,
  cancelSummary,
  confirmSensitive,
  rebuildInOldFormat,
  retryLoad,
  retrySummary,
  showPreviousResult,
  summaryState,
} from '../lib/summary.svelte.ts'
import { summaryElapsed, summaryLowMemoryText } from '../lib/summary-ui.ts'
import { closeTranscript, selectTab } from '../lib/ui.svelte.ts'

let confirmHead = $state<HTMLElement | null>(null)

const runtimeMissing = $derived(summaryState.blockReason === 'runtime_missing')
const unsupportedArtifact = $derived(
  summaryState.phase === 'error'
    ? summaryState.error?.code === 'schema_unsupported'
    : summaryState.stateName === 'unsupported',
)
const hardBlock = $derived(
  summaryState.blockReason === 'too_short' ||
    summaryState.blockReason === 'unsupported' ||
    summaryState.blockReason === 'runtime_missing' ||
    summaryState.blockReason === 'low_memory',
)
const blockingText = $derived.by(() => {
  switch (summaryState.blockReason) {
    case 'low_memory':
      return summaryLowMemoryText(summaryState.limits)
    case 'runtime_missing':
      return 'Локальный движок итогов не установлен. Переустановите приложение из релизной сборки.'
    case 'too_short':
      return 'В записи мало текста для итогов.'
    case 'unsupported':
      return 'Итоги сохранены в более новом формате. Обновите приложение или соберите заново в старом формате.'
    default:
      return ''
  }
})
const errorCode = $derived(summaryState.error?.code || '')
const shortRetry = $derived(
  errorCode === 'timeout' || errorCode === 'output_thin' || errorCode === 'output_capped',
)
const settingsRetry = $derived(
  errorCode === 'runtime_missing' ||
    errorCode === 'low_memory' ||
    errorCode === 'oom' ||
    errorCode === 'model_load' ||
    shortRetry,
)

$effect(() => {
  if (summaryState.phase === 'confirm-sensitive') {
    void tick().then(() => confirmHead?.focus())
  }
})

const openSettings = (): void => {
  selectTab('models')
}

const retryShort = async (): Promise<void> => {
  // «Попробовать „Кратко“» — разовый перезапуск: сохранённую настройку объёма
  // не меняем, иначе все следующие итоги собираются кратко.
  await retrySummary({ detail: 'short' })
}
</script>

{#if summaryState.phase === 'generating'}
  <div class="summary-progress">
    <div class="summary-progress-head">
      <span>{summaryState.stage || 'Собираю итоги…'}</span>
      <span class="summary-pct">{summaryState.pct}%</span>
    </div>
    <div
      class="vu-track progress-track"
      role="progressbar"
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={summaryState.pct}
      aria-valuetext={summaryState.stage || 'Сборка итогов'}
      aria-label="Прогресс сборки итогов"
    >
      <div class="vu-bar" style={`width: ${summaryState.pct}%`}></div>
    </div>
    <div class="summary-progress-foot">
      <span class="help-text">Прошло {summaryElapsed(summaryState.elapsedSec)}</span>
      <button
        class="btn-secondary btn-sm"
        disabled={!summaryState.jobId}
        onclick={() => void cancelSummary()}
      >
        Остановить
      </button>
    </div>
    {#if summaryState.note}<div class="help-text">{summaryState.note}</div>{/if}
  </div>
{:else if summaryState.phase === 'confirm-sensitive'}
  <div class="summary-confirm" role="group" aria-labelledby="summary-confirm-title">
    <div
      class="summary-confirm-title"
      id="summary-confirm-title"
      tabindex="-1"
      bind:this={confirmHead}
    >
      Шаблон «{summaryState.pendingPresetId
        ? summaryState.presets.find((p) => p.id === summaryState.pendingPresetId)?.label ||
          summaryState.chosenPresetId
        : summaryState.chosenPresetId}» относится к чувствительным темам
    </div>
    <div class="help-text">
      {summaryState.presets.find((p) => p.id === summaryState.pendingPresetId)?.caution ||
        'Проверьте формулировки.'}
    </div>
    <div class="summary-actions">
      <button class="btn-primary" onclick={confirmSensitive}>Собрать итоги</button>
      <button class="btn-secondary" onclick={cancelSensitive}>Отмена</button>
    </div>
  </div>
{:else if summaryState.phase === 'error' && summaryState.error}
  <div class="summary-error" role="alert">
    <div class="summary-error-text">{summaryState.error.message}</div>
    <div class="summary-actions">
      {#if unsupportedArtifact}
        <button class="btn-primary btn-sm" onclick={() => void rebuildInOldFormat()}>
          Собрать в старом формате
        </button>
      {:else if summaryState.error.scope === 'load'}
        <button class="btn-primary btn-sm" onclick={retryLoad}>Повторить</button>
      {:else}
        <button class="btn-primary btn-sm" onclick={() => void retrySummary()}>Повторить</button>
      {/if}
      {#if shortRetry}
        <button class="btn-secondary btn-sm" onclick={() => void retryShort()}>
          Попробовать «Кратко»
        </button>
      {/if}
      {#if settingsRetry}
        <button class="btn-secondary btn-sm" onclick={openSettings}>Настроить</button>
      {/if}
      {#if summaryState.record}
        <button class="link-btn" onclick={showPreviousResult}>Открыть прежние итоги</button>
      {/if}
    </div>
  </div>
{:else if hardBlock}
  <div class="summary-blocked">
    <div>{blockingText}</div>
    <div class="summary-actions">
      {#if unsupportedArtifact}
        <button class="btn-primary btn-sm" onclick={() => void rebuildInOldFormat()}>
          Собрать в старом формате
        </button>
      {:else if runtimeMissing || summaryState.blockReason === 'low_memory'}
        <button class="btn-primary btn-sm" onclick={retryLoad}>Повторить</button>
        <button class="btn-secondary btn-sm" onclick={openSettings}>Настроить</button>
      {:else if summaryState.blockReason === 'too_short'}
        <button class="btn-secondary btn-sm" onclick={closeTranscript}>Другая запись</button>
      {/if}
    </div>
  </div>
{:else if summaryState.phase === 'loading'}
  <div class="summary-loading">
    <span>Загружаю итоги…</span>
    <div class="vu-track progress-track summary-indeterminate" aria-hidden="true">
      <div class="vu-bar"></div>
    </div>
  </div>
{/if}

<style>
  .summary-progress, .summary-confirm {
    display: flex; flex-direction: column; gap: 8px;
    min-width: 0; max-width: 100%; box-sizing: border-box; overflow-wrap: anywhere;
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-inner); padding: 12px 14px;
    font-size: 12.5px; line-height: 1.5; color: var(--text-primary);
  }
  .summary-progress-head, .summary-progress-foot {
    display: flex; align-items: center; justify-content: space-between;
    gap: 8px; flex-wrap: wrap;
  }
  .summary-pct { font-variant-numeric: tabular-nums; font-weight: 700; }
  .summary-confirm-title { font-size: 13px; font-weight: 700; }
  .summary-confirm-title:focus-visible { outline: 2px solid var(--accent-blue); outline-offset: 2px; }
  .summary-error, .summary-blocked {
    display: flex; flex-direction: column; gap: 8px;
    min-width: 0; max-width: 100%; box-sizing: border-box; overflow-wrap: anywhere;
    padding: 10px 12px;
    border-radius: var(--radius-inner);
    font-size: 12px; line-height: 1.45;
  }
  .summary-error {
    background: var(--accent-rec-bg);
    border: 1px solid var(--accent-rec-border);
    color: var(--accent-rec);
  }
  .summary-error-text {
    color: var(--accent-rec);
    overflow-wrap: anywhere;
  }
  .summary-blocked {
    background: var(--accent-amber-bg);
    border: 1px solid var(--accent-amber-border);
    color: var(--accent-amber);
  }
  .summary-error :global(.btn-primary),
  .summary-blocked :global(.btn-primary) {
    background: var(--bg-elevated);
    border-color: currentColor;
    color: inherit;
  }
  .summary-error :global(.btn-primary:hover),
  .summary-blocked :global(.btn-primary:hover) {
    background: var(--bg-inset);
  }
  .summary-loading { display: flex; flex-direction: column; gap: 8px; padding: 4px 0; }
  .summary-indeterminate .vu-bar {
    width: 40%; animation: summary-slide 1.2s var(--ease-spring) infinite alternate;
  }
  .summary-actions { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .summary-actions button:focus-visible {
    outline: 2px solid var(--accent-blue); outline-offset: 2px;
  }
  @keyframes summary-slide { from { transform: translateX(0); } to { transform: translateX(150%); } }
  @media (max-width: 720px) {
    .summary-actions { flex-direction: column; align-items: stretch; }
    .summary-actions .btn-primary, .summary-actions .btn-secondary {
      width: 100%; min-height: 40px;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .summary-indeterminate .vu-bar { animation: none; width: 100%; }
  }
</style>
