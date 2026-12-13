<script lang="ts">
import { tick } from 'svelte'
import type { SummaryDetail, SummaryItem, Utterance } from '../lib/api'
import { settings } from '../lib/settings.svelte.ts'
import {
  cancelSensitive,
  copySummary,
  exportSummary,
  generateSummary,
  loadSummary,
  pickPreset,
  sameRecording,
  saveSummarySettings,
  stopSummaryPolling,
  summaryState,
  updateStaleSummary,
} from '../lib/summary.svelte.ts'
import { summaryPreset } from '../lib/summary-ui.ts'
import { engine, transcript } from '../lib/transcript.svelte.ts'
import SummaryPresetPicker from './summary-preset-picker.svelte'
import SummaryResult from './summary-result.svelte'
import SummaryStage from './summary-stage.svelte'
import SummarySuggestion from './summary-suggestion.svelte'

type Props = {
  file: string
  transcriptMarkdown: () => string
  utterances?: Utterance[]
  activeEvidenceKey?: string
  playingEvidenceKey?: string
  onselectevidence?: (
    sectionId: string,
    itemIndex: number,
    item: SummaryItem,
    turns: number[],
  ) => void
  ontoggleplay?: (sectionId: string, itemIndex: number, item: SummaryItem, turns: number[]) => void
}
let {
  file,
  transcriptMarkdown,
  utterances = [],
  activeEvidenceKey = '',
  playingEvidenceKey = '',
  onselectevidence,
  ontoggleplay,
}: Props = $props()

let panelEl = $state<HTMLElement | null>(null)
let pickerOpen = $state(false)
let pickerAnchor = $state<HTMLElement | null>(null)
let loadedFor = ''
let wasGenerating = false

$effect(() => {
  if (file && file !== loadedFor && settings.summaryFeature !== false) {
    loadedFor = file
    void loadSummary(file)
  }
})

$effect(() => () => {
  stopSummaryPolling()
})

const visible = $derived(
  settings.summaryFeature !== false &&
    transcript.hasText &&
    summaryState.capabilities?.summary_supported !== false &&
    !(sameRecording(summaryState.file, file) && summaryState.blockReason === 'no_text'),
)
const classification = $derived(
  summaryState.phase === 'suggest' && !summaryState.record && summaryState.classification?.preset_id
    ? summaryState.classification
    : null,
)
const currentPreset = $derived(
  summaryPreset(
    summaryState.phase === 'confirm-sensitive'
      ? summaryState.pendingPresetId || summaryState.chosenPresetId
      : summaryState.record?.preset_id ||
          summaryState.chosenPresetId ||
          summaryState.classification?.preset_id ||
          '',
    summaryState.presets,
  ),
)
const hardBlock = $derived(
  summaryState.blockReason === 'too_short' ||
    summaryState.blockReason === 'unsupported' ||
    summaryState.blockReason === 'runtime_missing' ||
    summaryState.blockReason === 'low_memory',
)
const softBlock = $derived(
  summaryState.blockReason === 'transcribing' ||
    summaryState.blockReason === 'recording' ||
    summaryState.blockReason === 'busy_summary' ||
    engine.running,
)
const modelMissing = $derived(
  summaryState.blockReason === 'model_missing' ||
    summaryState.blockReason === 'model_download' ||
    summaryState.model?.is_installed === false,
)
const primaryPreset = $derived(
  summaryPreset(
    summaryState.chosenPresetId ||
      summaryState.classification?.preset_id ||
      summaryState.settings?.default_preset ||
      '',
    summaryState.presets,
  ),
)
const canGenerate = $derived(!hardBlock && !softBlock && !modelMissing && Boolean(primaryPreset))
const canRegenerate = $derived(
  !hardBlock &&
    !softBlock &&
    !modelMissing &&
    Boolean(summaryState.record?.preset_id || primaryPreset),
)
const softBlockText = $derived.by(() => {
  if (summaryState.blockReason === 'transcribing') {
    return 'Идёт расшифровка. Итоги можно собрать после её окончания.'
  }
  if (summaryState.blockReason === 'recording') {
    return 'Идёт запись. Итоги можно собрать после её окончания.'
  }
  if (summaryState.blockReason === 'busy_summary') {
    return 'Итоги уже собираются для другой записи. Повторите позже.'
  }
  if (engine.running) {
    return 'Идёт расшифровка. Итоги можно собрать после её окончания.'
  }
  return ''
})
const liveText = $derived.by(() => {
  if (summaryState.phase === 'generating') return summaryState.stage || 'Собираю итоги'
  if (summaryState.phase === 'result' && summaryState.record) return 'Итоги готовы'
  if (summaryState.phase === 'error') return 'Не удалось собрать итоги'
  return ''
})

$effect(() => {
  if (summaryState.phase === 'generating') wasGenerating = true
  if (summaryState.phase === 'result' && wasGenerating) {
    const inside = panelEl?.contains(document.activeElement)
    wasGenerating = false
    if (inside) {
      void tick().then(() => panelEl?.querySelector<HTMLElement>('.summary-heading')?.focus())
    }
  }
})

const openPickerAt = (e: MouseEvent): void => {
  pickerAnchor = e.currentTarget instanceof HTMLElement ? e.currentTarget : null
  pickerOpen = true
}
const closePicker = (): void => {
  pickerOpen = false
}
const choose = (id: string): void => {
  pickerOpen = false
  void pickPreset(id)
}
const regenerate = (): void => {
  const record = summaryState.record
  if (record) void generateSummary(record.preset_id, { force: true })
}
const changeDetail = async (next: SummaryDetail): Promise<void> => {
  const cur = summaryState.settings?.detail ?? summaryState.record?.detail
  if (cur !== next) {
    await saveSummarySettings({ detail: next })
  }
  const record = summaryState.record
  if (record && next !== record.detail && canRegenerate) {
    void generateSummary(record.preset_id, { force: true, detail: next })
  }
}
const onWindowKey = (e: KeyboardEvent): void => {
  if (!visible || e.key !== 'Escape') return
  if (pickerOpen) {
    e.preventDefault()
    e.stopPropagation()
    closePicker()
    return
  }
  if (summaryState.phase === 'confirm-sensitive') {
    e.preventDefault()
    e.stopPropagation()
    cancelSensitive()
  }
}
</script>

<svelte:window onkeydowncapture={onWindowKey} />

{#if visible}
  <section
    class="summary-block"
    class:is-suggest={summaryState.phase === 'suggest' || summaryState.phase === 'loading'}
    aria-label="Итоги встречи"
    aria-busy={summaryState.generating}
    bind:this={panelEl}
  >
    <div class="summary-body" id="summary-body">
      {#if summaryState.notice && summaryState.phase !== 'generating'}
        <div class="summary-notice">{summaryState.notice}</div>
      {/if}
      {#if softBlock && summaryState.phase === 'result'}
        <div class="summary-blocked">{softBlockText}</div>
      {/if}
      {#if summaryState.phase === 'result' && summaryState.record}
        <SummaryResult
          record={summaryState.record}
          {utterances}
          {activeEvidenceKey}
          {playingEvidenceKey}
          stale={summaryState.stale}
          detail={summaryState.settings?.detail ?? summaryState.record.detail}
          sensitive={currentPreset?.sensitive ?? false}
          caution={currentPreset?.caution ?? ''}
          regenerateDisabled={!canRegenerate}
          onregenerate={regenerate}
          onupdate={updateStaleSummary}
          onchange={openPickerAt}
          ondetailchange={(d) => void changeDetail(d)}
          oncopy={() => void copySummary()}
          onexport={() => void exportSummary(transcriptMarkdown())}
          {onselectevidence}
          {ontoggleplay}
        />
      {:else if summaryState.phase === 'suggest' && !hardBlock}
        <SummarySuggestion
          {classification}
          {canGenerate}
          blockingText={softBlockText}
          onopenpickerat={openPickerAt}
        />
      {:else}
        <SummaryStage />
      {/if}
    </div>

    <div class="sr-only" aria-live="polite">{liveText}</div>
  </section>

  <SummaryPresetPicker
    open={pickerOpen}
    presets={summaryState.presets}
    recommendedId={summaryState.classification?.preset_id || ''}
    currentId={summaryState.record?.preset_id || summaryState.chosenPresetId}
    anchor={pickerAnchor}
    onpick={choose}
    onclose={closePicker}
  />
{/if}

<style>
  .summary-block {
    display: flex; flex-direction: column; gap: 8px; flex-shrink: 0;
    background: #fff; border: 1px solid var(--border-card);
    border-radius: var(--radius-inner); padding: 10px 12px; min-width: 0;
  }
  :global(.transcript-summary-wrap) .summary-block {
    background: transparent;
    border: none;
    border-radius: 0;
    padding: 0;
    box-shadow: none;
    height: 100%;
    flex: 1;
    overflow-y: auto;
  }
  :global(.transcript-summary-wrap) .summary-block.is-suggest {
    background: transparent;
    border: none;
    padding: 0;
    box-shadow: none;
  }
  :global(.transcript-summary-wrap) .summary-block.is-suggest::after {
    display: none;
  }
  :global(.transcript-summary-wrap) .summary-body {
    max-height: none;
    flex: 1;
  }
  .summary-block.is-suggest {
    position: relative;
    overflow: hidden;
    padding: 14px 16px 16px;
    border-color: rgba(15, 30, 51, 0.08);
    border-radius: var(--radius-card);
    background:
      radial-gradient(120% 150% at 0% 0%, rgba(36, 86, 198, 0.055), transparent 46%),
      linear-gradient(180deg, #ffffff 0%, #fbfcfe 100%);
    box-shadow:
      0 1px 2px rgba(15, 30, 51, 0.04),
      0 24px 60px -48px rgba(15, 30, 51, 0.35);
  }
  .summary-block.is-suggest::after {
    content: "";
    position: absolute;
    inset: 0;
    border-radius: inherit;
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.9);
    pointer-events: none;
  }
  .summary-block.is-suggest > * { position: relative; z-index: 1; }
  .summary-body {
    display: flex; flex-direction: column; gap: 12px;
    max-height: min(38vh, 420px); overflow-y: auto; padding-right: 2px; min-height: 0;
  }
  .summary-body > :global(.summary-result) { max-width: 78ch; }
  .summary-notice {
    font-size: 12px; color: var(--text-muted); background: var(--bg-inset);
    border: 1px solid var(--border-soft); border-radius: var(--radius-sm); padding: 6px 9px;
  }
  .summary-blocked {
    font-size: 12px; color: var(--accent-amber); background: var(--accent-amber-bg);
    border: 1px solid #e8d6a8; border-radius: var(--radius-inner); padding: 8px 12px;
    line-height: 1.45;
  }
  .sr-only {
    position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px;
    overflow: hidden; clip: rect(0, 0, 0, 0); white-space: nowrap; border: 0;
  }
  @media (max-width: 720px) {
    .summary-block { min-height: 104px; padding: 10px; }
    .summary-block.is-suggest { padding: 12px; }
    .summary-body { max-height: none; overflow: visible; padding-right: 0; }
  }
  @media print {
    .summary-block { display: none !important; }
  }
</style>
