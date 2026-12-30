<script lang="ts">
import type { SummaryDetail, SummaryItem, SummaryRecord, Utterance } from '../lib/api'
import { fmtClockShort } from '../lib/api'
import { renderInline } from '../lib/markdown'
import { resolveItemTurns } from '../lib/summary-evidence.ts'
import {
  summaryDate,
  summaryDuration,
  summaryItemConfidenceNote,
  summaryWarnings,
} from '../lib/summary-ui.ts'
import Notice from './notice.svelte'

type Props = {
  record: SummaryRecord
  utterances?: Utterance[]
  activeEvidenceKey?: string
  playingEvidenceKey?: string
  stale: boolean
  detail?: SummaryDetail
  sensitive?: boolean
  caution?: string
  regenerateDisabled?: boolean
  onregenerate: () => void
  onupdate: () => void
  onchange: (e: MouseEvent) => void
  ondetailchange?: (d: SummaryDetail) => void
  oncopy: () => void
  onexport: () => void
  onselectevidence?: (
    sectionId: string,
    itemIndex: number,
    item: SummaryItem,
    turns: number[],
  ) => void
  ontoggleplay?: (sectionId: string, itemIndex: number, item: SummaryItem, turns: number[]) => void
}
let {
  record,
  utterances = [],
  activeEvidenceKey = '',
  playingEvidenceKey = '',
  stale,
  detail = record.detail,
  sensitive = false,
  caution = '',
  regenerateDisabled = false,
  onregenerate,
  onupdate,
  onchange,
  ondetailchange,
  oncopy,
  onexport,
  onselectevidence,
  ontoggleplay,
}: Props = $props()

let warnings = $derived(summaryWarnings(record))
const english = $derived(
  record.output_language ? record.output_language === 'en' : record.language === 'en',
)
const noAssignee = $derived(english ? 'unassigned' : 'не назначен')
const noDeadline = $derived(english ? 'deadline not stated' : 'срок не назван')
const turnsByKey = $derived.by(() => {
  const map = new Map<string, number[]>()
  for (const section of record.sections) {
    for (let i = 0; i < section.items.length; i += 1) {
      map.set(`${section.id}:${i}`, resolveItemTurns(section.items[i], utterances))
    }
  }
  return map
})
</script>

<div class="summary-result" data-summary-result>
  <div class="summary-subhead">
    <div class="summary-subhead-left">
      <button
        type="button"
        class="summary-preset-chip"
        onclick={(e) => onchange(e)}
        title={`${record.preset_label || 'Шаблон'} — нажмите, чтобы сменить шаблон`}
      >
        <span>{record.preset_label || 'Шаблон'}</span>
        <span class="arrow">▾</span>
      </button>
      {#if sensitive}
        <span class="summary-badge draft">Черновик</span>
      {/if}
      {#if stale}
        <span class="summary-badge warn">Расшифровка изменена</span>
      {/if}
    </div>
    <div class="summary-subhead-right">
      {#if ondetailchange}
        <div class="seg-bar summary-detail-mini" role="group" aria-label="Подробность итогов">
          {#each [['short', 'Кратко'], ['normal', 'Обычно'], ['long', 'Подробно']] as const as [val, label] (val)}
            <button
              type="button"
              class="seg-item {detail === val ? 'active' : ''}"
              disabled={regenerateDisabled}
              onclick={() => ondetailchange(val)}
            >
              {label}
            </button>
          {/each}
        </div>
      {/if}
      <button
        type="button"
        class="btn-secondary btn-sm"
        onclick={oncopy}
        title="Копировать итоги в буфер"
      >
        Копировать
      </button>
    </div>
  </div>

  {#if stale}
    <Notice tone="warn">
      <span>Итоги собраны до правки расшифровки.</span>
      <button class="btn-secondary btn-sm" disabled={regenerateDisabled} onclick={onupdate}>Обновить итоги</button>
    </Notice>
  {/if}

{#snippet itemBody(
  item: SummaryItem,
  isLowConfidence: boolean,
  confidenceNote: string | undefined,
  turns: number[],
)}
  <span class="summary-bullet" aria-hidden="true">•</span>
  <span class="summary-text">
    {#each renderInline(item.text) as seg}
      {#if seg.kind === 'bold'}
        <strong>{seg.value}</strong>
      {:else if seg.kind === 'code'}
        <code>{seg.value}</code>
      {:else}{seg.value}{/if}
    {/each}
    {#if item.role === 'task'}
      <span class="summary-task">
        — {item.task?.assignee || noAssignee}, {item.task?.deadline || noDeadline}
      </span>
    {/if}
    {#if isLowConfidence}
      <span class="summary-low-badge">
        неточно{confidenceNote ? `: ${confidenceNote}` : ''}
      </span>
    {/if}
    {#if turns.length > 0}
      <span class="summary-timecode">
        {fmtClockShort(utterances[turns[0]]?.start ?? 0)}{turns.length > 1
          ? ` · ${turns.length} репл.`
          : ''}
      </span>
    {/if}
  </span>
{/snippet}

{#each record.sections as section (section.id)}
    {#if section.items.length > 0}
      <section class="summary-section">
        <h3 class="summary-heading" tabindex="-1">{section.title}</h3>
        <ul class="summary-items">
          {#each section.items as item, i (i)}
            {const itemKey = $derived(`${section.id}:${i}`)}
            {const turns = $derived(turnsByKey.get(itemKey) ?? [])}
            {const isActive = $derived(activeEvidenceKey === itemKey)}
            {const isPlaying = $derived(playingEvidenceKey === itemKey)}
            {const isLowConfidence = $derived(item.confidence === 'low')}
            {const confidenceNote = $derived(summaryItemConfidenceNote(item))}
            <li
              class="summary-item {turns.length > 0 ? 'has-evidence' : ''} {isLowConfidence ? 'is-low-confidence' : ''} {isActive ? 'is-active' : ''} {isPlaying ? 'is-playing' : ''}"
              data-confidence={item.confidence ?? undefined}
              title={confidenceNote}
            >
              {#if turns.length > 0}
                <button
                  type="button"
                  class="summary-claim"
                  title={confidenceNote
                    ? `${confidenceNote} · Подсветить реплики в расшифровке`
                    : 'Подсветить реплики в расшифровке'}
                  onclick={() => onselectevidence?.(section.id, i, item, turns)}
                >
                  {@render itemBody(item, isLowConfidence, confidenceNote, turns)}
                </button>
                <button
                  type="button"
                  class="summary-play-btn {isPlaying ? 'is-playing' : ''}"
                  aria-label={isPlaying ? 'Остановить озвучку реплик' : 'Прослушать опорные реплики'}
                  title={isPlaying ? 'Остановить' : 'Прослушать опорные реплики'}
                  onclick={(e) => {
                    e.stopPropagation()
                    ontoggleplay?.(section.id, i, item, turns)
                  }}
                >
                  {#if isPlaying}
                    <svg width="9" height="9" viewBox="0 0 10 10" fill="currentColor" aria-hidden="true">
                      <rect x="1.5" y="1.5" width="7" height="7" rx="1" />
                    </svg>
                  {:else}
                    <svg width="9" height="10" viewBox="0 0 10 10" fill="currentColor" aria-hidden="true">
                      <polygon points="2.5,1 9,5 2.5,9" />
                    </svg>
                  {/if}
                </button>
              {:else}
                {@render itemBody(item, isLowConfidence, confidenceNote, turns)}
              {/if}
            </li>
          {/each}
        </ul>
      </section>
    {/if}
  {/each}

  {#if warnings.length > 0}
    <details class="summary-warnings-details">
      <summary class="summary-warnings-summary">
        <span class="summary-warnings-title">Замечания к расшифровке</span>
        <span class="summary-warnings-count">{warnings.length}</span>
      </summary>
      <ul class="summary-warnings-list">
        {#each warnings as warning}
          <li>{warning}</li>
        {/each}
      </ul>
    </details>
  {/if}

  <div class="summary-meta">
    <div class="summary-meta-info">
      <span>{summaryDate(record.created_at)} · {summaryDuration(record.duration_ms)}</span>
      {#if record.model_title}
        <span class="summary-meta-model">· {record.model_title}</span>
      {/if}
    </div>
    <div class="summary-footer-actions">
      <button class="btn-secondary btn-sm" disabled={regenerateDisabled} onclick={onregenerate}>
        Собрать заново
      </button>
      <button class="btn-secondary btn-sm" onclick={onexport}>
        Скачать .md
      </button>
    </div>
  </div>

  <p class="summary-disclaimer">
    {caution || 'Проверьте имена, сроки и решения.'}
  </p>
</div>

<style>
  .summary-result {
    display: flex;
    flex-direction: column;
    gap: 12px;
    min-width: 0;
  }
  .summary-subhead {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: 8px;
    padding-bottom: 8px;
    border-bottom: 1px solid var(--border-soft);
  }
  .summary-subhead-left {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
    max-width: 100%;
    min-width: 0;
  }
  .summary-subhead-right {
    display: inline-flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    flex-wrap: wrap;
    width: 100%;
  }
  .summary-detail-mini .seg-item {
    flex: 0 0 auto;
    padding: 3px 7px;
    font-size: 11px;
  }
  .summary-preset-chip {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    min-width: 0;
    max-width: 100%;
    white-space: nowrap;
    background: var(--bg-inset);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-pill);
    padding: 3px 10px;
    font: inherit;
    font-size: 12px;
    font-weight: 600;
    color: var(--text-primary);
    cursor: pointer;
    transition: all 140ms ease;
    line-height: 1.35;
  }
  .summary-preset-chip > span:first-child {
    overflow: hidden;
    text-overflow: ellipsis;
    min-width: 0;
  }
  .summary-preset-chip:hover {
    background: var(--bg-elevated);
    border-color: #cbd5e1;
    color: var(--accent-blue);
  }
  .summary-preset-chip .arrow {
    font-size: 10px;
    color: var(--text-muted);
    flex-shrink: 0;
  }
  .summary-preset-chip:hover .arrow {
    color: var(--accent-blue);
  }
  .summary-badge {
    font-size: 11px;
    font-weight: 600;
    border: 1px solid var(--border-card);
    border-radius: var(--radius-pill);
    padding: 1px 7px;
    background: var(--bg-elevated);
    white-space: nowrap;
  }
  .summary-badge.warn,
  .summary-badge.draft {
    color: var(--accent-amber);
    border-color: #d9b45c;
  }
  .summary-warnings-details {
    overflow: hidden;
    border: 1px solid var(--border-soft);
    background: var(--bg-inset);
    border-radius: var(--radius-inner);
    font-size: 12px;
    color: var(--text-muted);
    line-height: 1.45;
  }
  .summary-warnings-summary {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 12px;
    cursor: pointer;
    font-weight: 600;
    color: var(--text-muted);
    list-style: none;
    user-select: none;
    transition: background 140ms ease, color 140ms ease;
  }
  .summary-warnings-summary::-webkit-details-marker {
    display: none;
  }
  .summary-warnings-summary::marker {
    content: '';
  }
  .summary-warnings-summary::before {
    content: '';
    flex: none;
    width: 6px;
    height: 6px;
    border-right: 1.5px solid var(--text-faint);
    border-bottom: 1.5px solid var(--text-faint);
    transform: rotate(-45deg);
    transition: transform 140ms var(--ease-spring), border-color 140ms ease;
  }
  .summary-warnings-details[open] > .summary-warnings-summary::before {
    transform: rotate(45deg);
  }
  .summary-warnings-summary:hover {
    background: var(--border-soft);
    color: var(--text-primary);
  }
  .summary-warnings-summary:hover::before {
    border-color: var(--text-muted);
  }
  .summary-warnings-summary:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: -2px;
    border-radius: inherit;
  }
  .summary-warnings-title {
    flex: 1;
    min-width: 0;
  }
  .summary-warnings-count {
    font-size: 11.5px;
    color: var(--text-faint);
    font-weight: 400;
    font-variant-numeric: tabular-nums;
  }
  .summary-warnings-list {
    list-style: none;
    margin: 0;
    padding: 0 12px 10px;
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 11.5px;
    color: var(--text-muted);
  }
  .summary-warnings-list li::before {
    content: '· ';
    font-weight: 700;
  }
  .summary-section {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .summary-heading {
    font-size: 12.5px;
    font-weight: 800;
    color: var(--text-primary);
    margin: 0;
  }
  .summary-heading:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: 2px;
  }
  .summary-items {
    list-style: none;
    display: flex;
    flex-direction: column;
    gap: 5px;
    margin: 0;
    padding: 0;
  }
  .summary-item {
    display: flex;
    align-items: flex-start;
    gap: 8px;
    font-size: 12.5px;
    line-height: 1.55;
    color: var(--text-primary);
    min-width: 0;
  }
  .summary-item.has-evidence {
    gap: 6px;
    padding: 2px 4px 2px 2px;
    border-left: 2px solid transparent;
    border-radius: 0 6px 6px 0;
    transition: background 140ms ease, border-color 140ms ease;
  }
  .summary-item.is-low-confidence {
    border-left: 2px solid #e2c26b;
    border-radius: 0 6px 6px 0;
    background: var(--bg-soft-warm);
    transition: background 140ms ease, border-color 140ms ease;
  }
  .summary-item.is-low-confidence:not(.has-evidence) {
    padding: 4px 6px;
  }
  .summary-item.has-evidence:not(.is-active):not(.is-playing):hover {
    background: rgba(36, 86, 198, 0.045);
  }
  .summary-item.has-evidence.is-low-confidence:not(.is-active):not(.is-playing):hover {
    background: var(--bg-soft-warm-hover);
  }
  /* Пониженная уверенность всегда уступает активному и воспроизводимому состоянию. */
  .summary-item.is-active,
  .summary-item.is-low-confidence.is-active {
    background: var(--evidence-bg);
    border-left-color: var(--accent-blue);
  }
  .summary-item.is-playing,
  .summary-item.is-low-confidence.is-playing {
    background: var(--evidence-active-bg);
    border-left-color: var(--accent-blue);
  }
  .summary-bullet {
    color: var(--text-faint);
    flex-shrink: 0;
    line-height: 1.55;
  }
  .summary-claim {
    display: flex;
    align-items: flex-start;
    gap: 7px;
    flex: 1 1 0%;
    min-width: 0;
    margin: 0;
    padding: 2px 4px;
    border: 0;
    border-radius: 5px;
    background: transparent;
    font: inherit;
    line-height: inherit;
    color: inherit;
    text-align: left;
    cursor: pointer;
  }
  .summary-claim:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: 1px;
  }
  .summary-text {
    flex: 1 1 auto;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .summary-timecode {
    display: inline-block;
    margin-left: 6px;
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--accent-blue);
    opacity: 0.78;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .summary-item.has-evidence:hover .summary-timecode,
  .summary-item.is-active .summary-timecode,
  .summary-item.is-playing .summary-timecode {
    opacity: 1;
  }
  .summary-play-btn {
    flex: 0 0 auto;
    width: 24px;
    height: 24px;
    margin-top: 1px;
    padding: 0;
    border: 0;
    border-radius: 50%;
    background: var(--accent-blue-soft);
    color: var(--accent-blue);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    transition: background 140ms ease, color 140ms ease;
  }
  .summary-play-btn:hover {
    background: var(--accent-blue-soft-hover);
  }
  .summary-play-btn.is-playing {
    background: var(--accent-blue);
    color: #ffffff;
  }
  .summary-play-btn:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: 2px;
  }
  .summary-task {
    color: var(--text-muted);
  }
  .summary-low-badge {
    display: inline-block;
    margin-left: 6px;
    padding: 0 5px;
    border-radius: 4px;
    background: var(--bg-soft-warm-border);
    color: #7c5812;
    font-size: 11px;
    line-height: 1.5;
  }
  .summary-meta {
    border-top: 1px solid var(--border-soft);
    padding-top: 10px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
    font-size: 11.5px;
    color: var(--text-faint);
  }
  .summary-meta-info {
    font-variant-numeric: tabular-nums;
  }
  .summary-meta-model {
    color: var(--text-muted);
  }
  .summary-footer-actions {
    display: flex;
    gap: 6px;
    align-items: center;
  }
  .summary-disclaimer {
    margin: 0;
    font-size: 11.5px;
    line-height: 1.5;
    color: var(--text-muted);
  }
  @media (max-width: 720px) {
    .summary-meta {
      flex-direction: column;
      align-items: stretch;
      gap: 8px;
    }
    .summary-footer-actions {
      flex-direction: column;
      align-items: stretch;
    }
    .summary-footer-actions .btn-secondary {
      min-height: 40px;
      justify-content: center;
    }
    .summary-item {
      flex-wrap: wrap;
    }
    .summary-item.has-evidence {
      flex-wrap: nowrap;
    }
  }
</style>
