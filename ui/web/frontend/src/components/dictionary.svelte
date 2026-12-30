<script lang="ts">
import { onMount } from 'svelte'
import {
  loadHotwords,
  saveHotwords,
  settings,
  toggleHotwordPreset,
} from '../lib/settings.svelte.ts'
import { toast } from '../lib/toast.svelte.ts'

type DictTab = 'mine' | 'presets'
type TypeFilter = 'all' | 'word' | 'sub'

let activeTab = $state<DictTab>('mine')
let typeFilter = $state<TypeFilter>('all')
let termInput = $state('')
let expandedPresets = $state<string[]>([])
let saving = $state(false)

onMount(() => {
  if (!settings.hotwordsLoaded) {
    void loadHotwords()
  }
})

const activePresetsList = $derived.by(() =>
  settings.hotwordPresets.filter((p) => settings.activeHotwordPresets.includes(p.id)),
)

const presetWordsCount = $derived.by(() =>
  activePresetsList.reduce((sum, p) => sum + p.terms.length, 0),
)

const counts = $derived.by(() => {
  let words = 0
  let subs = 0
  for (const t of settings.hotwords) {
    if (t.includes(' => ')) subs++
    else words++
  }
  return { all: settings.hotwords.length, words, subs }
})

const filteredHotwords = $derived.by(() => {
  const q = termInput.trim().toLowerCase()
  const norm = q.replace(/\s*(=>|->|=)\s*/, ' => ')
  return settings.hotwords.filter((x) => {
    const isPair = x.includes(' => ')
    if (typeFilter === 'word' && isPair) return false
    if (typeFilter === 'sub' && !isPair) return false
    if (!q) return true
    return x.toLowerCase().includes(q) || x.toLowerCase().includes(norm)
  })
})

const filteredSubs = $derived.by(() => filteredHotwords.filter((x) => x.includes(' => ')))
const filteredWords = $derived.by(() => filteredHotwords.filter((x) => !x.includes(' => ')))

const isExactMatch = $derived.by(() => {
  const q = termInput.trim().toLowerCase()
  if (!q) return false
  const norm = q.replace(/\s*(=>|->|=)\s*/, ' => ')
  return settings.hotwords.some((x) => x.toLowerCase() === q || x.toLowerCase() === norm)
})

const addTerm = async (): Promise<void> => {
  if (saving) return
  let t = termInput.trim()
  if (!t) return

  if (t.includes('=')) {
    t = t.replace(/\s*=>\s*|\s*=\s*/, ' => ')
  } else if (t.includes('->')) {
    t = t.replace(/\s*->\s*/, ' => ')
  }
  if (settings.hotwords.some((x) => x.toLowerCase() === t.toLowerCase())) {
    toast(`«${t}» уже в словаре`)
    return
  }
  if (settings.hotwords.length >= 500) {
    toast('Словарь полон: 500 из 500. Удалите лишнее.', 'error')
    return
  }
  saving = true
  try {
    // Поле чистим только после подтверждения: иначе набранный термин
    // исчезает при ошибке сети или валидации.
    if (await saveHotwords([t, ...settings.hotwords], settings.ctcEnabled)) termInput = ''
  } finally {
    saving = false
  }
}

const removeTerm = async (t: string): Promise<void> => {
  if (saving) return
  saving = true
  try {
    await saveHotwords(
      settings.hotwords.filter((x) => x !== t),
      settings.ctcEnabled,
    )
  } finally {
    saving = false
  }
}

const onTogglePreset = async (id: string): Promise<void> => {
  if (saving) return
  saving = true
  try {
    await toggleHotwordPreset(id)
  } finally {
    saving = false
  }
}

const toggleExpand = (id: string): void => {
  expandedPresets = expandedPresets.includes(id)
    ? expandedPresets.filter((x) => x !== id)
    : [...expandedPresets, id]
}

const formatTerm = (term: string): string => term.replace(' => ', ' → ')
</script>

<div class="dict-page">
  <div class="dict-head">
    <div>
      <h2 class="card-title">Словарь терминов</h2>
      <p class="help-text">
        Термины «на слух» подсказываются модели при распознавании, автозамены «было → стало» исправляют готовый текст.
      </p>
    </div>
    <div class="dict-badges">
      <span class="dict-count-badge">Личный: {settings.hotwords.length} / 500</span>
      {#if presetWordsCount > 0}
        <span class="dict-count-badge dict-count-ok">+ Пресеты: {presetWordsCount} (вне лимита)</span>
      {/if}
    </div>
  </div>

  <div class="seg-bar" role="tablist" aria-label="Разделы словаря">
    <button
      type="button"
      role="tab"
      aria-selected={activeTab === 'mine'}
      class={["seg-item", { active: activeTab === 'mine' }]}
      onclick={() => (activeTab = 'mine')}
    >
      Мой словарь ({settings.hotwords.length})
    </button>
    <button
      type="button"
      role="tab"
      aria-selected={activeTab === 'presets'}
      class={["seg-item", { active: activeTab === 'presets' }]}
      onclick={() => (activeTab = 'presets')}
    >
      Готовые пресеты ({settings.activeHotwordPresets.length} вкл.)
    </button>
  </div>

  {#if activeTab === 'mine'}
    <div class="active-presets-strip">
      <span class="strip-label">Пресеты:</span>
      {#if activePresetsList.length > 0}
        <div class="active-presets-pills">
          {#each activePresetsList as preset (preset.id)}
            <span class="mini-ok-pill">✓ {preset.name} ({preset.terms.length})</span>
          {/each}
        </div>
      {:else}
        <span class="strip-empty">не подключены</span>
      {/if}
    </div>

    <div class="dict-input-wrap">
      <div class="dict-input-box">
        <input
          type="text"
          class="input-field dict-input"
          placeholder="Поиск или новый термин («Docker», «мерши = merge»)"
          autocomplete="off"
          aria-label="Поиск или новый термин"
          bind:value={termInput}
          onkeydown={(e) => {
            if (e.key === 'Enter') void addTerm()
            else if (e.key === 'Escape' && termInput) {
              e.preventDefault()
              termInput = ''
            }
          }}
        />
        {#if termInput}
          <button
            type="button"
            class="dict-input-clear"
            title="Очистить поиск (Esc)"
            aria-label="Очистить поиск"
            onclick={() => (termInput = '')}
          >✕</button>
        {/if}
      </div>
      <button
        type="button"
        class="btn-primary"
        disabled={saving || !termInput.trim() || isExactMatch}
        onclick={() => void addTerm()}
      >Добавить</button>
    </div>

    {#if termInput.trim() && !isExactMatch}
      {const preview = $derived(termInput.trim().replace(/\s*(=>|->|=)\s*/, ' → '))}
      <div class="dict-add-bar">
        Нажмите <strong>Enter</strong>, чтобы добавить «{preview}»
      </div>
    {/if}

    <div class="pill-filters" role="group" aria-label="Фильтр по типу">
      <button
        type="button"
        class={["filter-pill", { active: typeFilter === 'all' }]}
        onclick={() => (typeFilter = 'all')}
      >
        Все <span class="pill-num">{counts.all}</span>
      </button>
      <button
        type="button"
        class={["filter-pill", { active: typeFilter === 'word' }]}
        onclick={() => (typeFilter = 'word')}
      >
        <span class="dot-blue" aria-hidden="true"></span>На слух <span class="pill-num">{counts.words}</span>
      </button>
      <button
        type="button"
        class={["filter-pill", { active: typeFilter === 'sub' }]}
        onclick={() => (typeFilter = 'sub')}
      >
        <span class="dot-amber" aria-hidden="true"></span>Замены <span class="pill-num">{counts.subs}</span>
      </button>
    </div>

    {#if settings.hotwords.length === 0}
      <div class="dict-empty">
        Личный словарь пока пуст. Добавьте специфические термины или подключите готовый набор на вкладке «Готовые пресеты».
      </div>
    {:else if filteredHotwords.length === 0}
      <div class="dict-empty">
        {#if termInput.trim()}
          По запросу «{termInput}» ничего не найдено. Нажмите «Добавить», чтобы включить термин в словарь.
        {:else}
          В выбранном фильтре пока нет записей.
        {/if}
      </div>
    {:else}
      {#if filteredSubs.length > 0}
        <div class="section-label">
          <span>Автозамены ({filteredSubs.length})</span>
          <span class="section-hint">было → стало</span>
        </div>
        <div class="subs-grid" role="list" aria-label="Автозамены">
          {#each filteredSubs as t (t)}
            {const [src, dst] = $derived(t.split(' => '))}
            <div class="sub-card" role="listitem">
              <div class="sub-pair">
                <span class="sub-from">{src}</span>
                <span class="sub-arr" aria-hidden="true">→</span>
                <span class="sub-to">{dst}</span>
              </div>
              <button
                type="button"
                class="dict-del"
                title={`Убрать «${t}» из словаря`}
                aria-label={`Убрать «${t}» из словаря`}
                onclick={() => void removeTerm(t)}
              >✕</button>
            </div>
          {/each}
        </div>
      {/if}

      {#if filteredWords.length > 0}
        <div class="section-label">
          <span>Термины на слух ({filteredWords.length})</span>
        </div>
        <div class="tag-cloud" role="list" aria-label="Термины на слух">
          {#each filteredWords as t (t)}
            <div class="word-tag" role="listitem">
              <span class="dot-blue" aria-hidden="true"></span>
              <span class="word-tag-text">{t}</span>
              <button
                type="button"
                class="dict-del"
                title={`Убрать «${t}» из словаря`}
                aria-label={`Убрать «${t}» из словаря`}
                onclick={() => void removeTerm(t)}
              >✕</button>
            </div>
          {/each}
        </div>
      {/if}
    {/if}
  {:else}
    <p class="help-text">
      Тематические наборы подключаются в один клик и <strong>не расходуют лимит 500</strong> личных слов.
      Включайте только нужные для ваших встреч, чтобы не перегружать подсказки модели.
    </p>
    <div class="presets-grid">
      {#each settings.hotwordPresets as preset (preset.id)}
        {const on = $derived(settings.activeHotwordPresets.includes(preset.id))}
        {const expanded = $derived(expandedPresets.includes(preset.id))}
        {const visibleTerms = $derived(expanded ? preset.terms : preset.terms.slice(0, 8))}
        {const rest = $derived(preset.terms.length - visibleTerms.length)}
        <div class={["preset-card", { on }]}>
          <div class="preset-card-top">
            <div>
              <div class="preset-name">
                {preset.name}
                <span class="preset-count">({preset.terms.length})</span>
              </div>
              <div class="preset-desc">{preset.description}</div>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={on}
              aria-label="Включить пресет {preset.name}"
              class={["switch", { on }]}
              disabled={saving}
              onclick={() => void onTogglePreset(preset.id)}
            ></button>
          </div>
          <div class="preset-preview">
            {#each visibleTerms as term (term)}
              <span class="preset-mini-tag">{formatTerm(term)}</span>
            {/each}
            {#if preset.terms.length > 8}
              <button
                type="button"
                class="preset-more-btn"
                onclick={() => toggleExpand(preset.id)}
              >
                {rest > 0 ? `+ ещё ${rest}` : 'Свернуть'}
              </button>
            {/if}
          </div>
        </div>
      {/each}
    </div>
  {/if}
</div>

<style>
  .dict-page {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .dict-head {
    display: flex;
    justify-content: space-between;
    align-items: flex-start;
    gap: 12px;
    flex-wrap: wrap;
  }
  .card-title {
    font-size: 16px;
    font-weight: 700;
    color: var(--text-primary);
    margin-bottom: 2px;
  }
  .help-text {
    font-size: 12.5px;
    color: var(--text-muted);
    line-height: 1.45;
  }
  .dict-badges {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
    flex-shrink: 0;
  }
  .dict-count-badge {
    font-size: 11px;
    font-family: var(--font-mono);
    color: var(--text-muted);
    background: var(--bg-inset);
    border: 1px solid var(--border-card);
    padding: 3px 9px;
    border-radius: var(--radius-pill);
    white-space: nowrap;
  }
  .dict-count-ok {
    color: var(--accent-ok);
    background: var(--accent-ok-bg);
    border-color: #bfe7d6;
    font-weight: 600;
  }
  .active-presets-strip {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
    padding: 7px 12px;
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-inner);
    font-size: 12px;
    color: var(--text-muted);
  }
  .strip-label {
    font-weight: 600;
    color: var(--text-muted);
  }
  .strip-empty {
    color: var(--text-faint);
  }
  .active-presets-pills {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .mini-ok-pill {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 2px 8px;
    border-radius: var(--radius-pill);
    background: var(--accent-ok-bg);
    border: 1px solid #bfe7d6;
    color: var(--accent-ok);
    font-size: 11.5px;
    font-weight: 600;
  }
  .dict-input-wrap {
    display: flex;
    gap: 8px;
    align-items: center;
  }
  .dict-input-box {
    position: relative;
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
  }
  .dict-input {
    width: 100%;
    padding-right: 32px;
  }
  .dict-input-clear {
    position: absolute;
    right: 8px;
    top: 50%;
    transform: translateY(-50%);
    border: none;
    background: transparent;
    cursor: pointer;
    color: var(--text-faint);
    font-size: 13px;
    line-height: 1;
    padding: 6px;
    border-radius: 4px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }
  .dict-input-clear:hover {
    color: var(--text-primary);
  }
  .dict-add-bar {
    font-size: 12px;
    color: var(--accent-blue);
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-sm);
    padding: 7px 12px;
    margin-top: -6px;
  }
  .pill-filters {
    display: flex;
    gap: 6px;
    align-items: center;
    flex-wrap: wrap;
  }
  .filter-pill {
    border: 1px solid var(--border-card);
    background: var(--bg-elevated);
    color: var(--text-muted);
    font-size: 12px;
    font-weight: 600;
    padding: 4px 10px;
    border-radius: var(--radius-pill);
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    gap: 5px;
    transition: border-color 140ms ease, color 140ms ease;
  }
  .filter-pill:hover {
    border-color: #cbd5e1;
    color: var(--text-primary);
  }
  .filter-pill.active {
    background: #16233a;
    border-color: #16233a;
    color: #fff;
  }
  .pill-num {
    font-family: var(--font-mono);
    font-size: 11px;
    opacity: 0.8;
  }
  .dot-blue {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--accent-blue);
    display: inline-block;
    flex-shrink: 0;
  }
  .dot-amber {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--accent-amber);
    display: inline-block;
    flex-shrink: 0;
  }
  .section-label {
    font-size: 11.5px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--text-faint);
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .section-hint {
    font-weight: 500;
    text-transform: none;
  }
  .subs-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 8px;
  }
  .sub-card {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 6px 8px 6px 11px;
    background: var(--bg-elevated);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    font-size: 12.5px;
    transition: border-color 140ms ease;
  }
  .sub-card:hover {
    border-color: #cbd5e1;
  }
  .sub-pair {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    overflow: hidden;
  }
  .sub-from {
    color: var(--text-muted);
    text-decoration: line-through;
    text-decoration-color: var(--text-faint);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .sub-arr {
    color: var(--text-faint);
    font-weight: 700;
    user-select: none;
    flex-shrink: 0;
  }
  .sub-to {
    color: var(--text-primary);
    font-weight: 700;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .tag-cloud {
    display: flex;
    flex-wrap: wrap;
    gap: 7px;
  }
  .word-tag {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 4px 7px 4px 11px;
    background: var(--bg-elevated);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-pill);
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text-primary);
    max-width: 100%;
    transition: border-color 140ms ease, background 140ms ease;
  }
  .word-tag:hover {
    border-color: #cbd5e1;
    background: var(--bg-inset);
  }
  .word-tag-text {
    word-break: break-word;
  }
  .dict-del {
    border: none;
    background: transparent;
    cursor: pointer;
    color: var(--text-faint);
    font-size: 12px;
    line-height: 1;
    width: 24px;
    height: 24px;
    border-radius: var(--radius-sm);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    opacity: 0.6;
    flex-shrink: 0;
    transition: opacity 120ms ease, color 120ms ease, background 120ms ease;
  }
  .dict-del:hover {
    opacity: 1;
    color: var(--accent-rec);
    background: var(--accent-rec-soft-hover);
  }
  .presets-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 10px;
  }
  .preset-card {
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    padding: 13px 14px;
    background: var(--bg-elevated);
    display: flex;
    flex-direction: column;
    gap: 9px;
    transition: border-color 140ms ease;
  }
  .preset-card.on {
    border-color: var(--accent-ok-border);
    background: var(--accent-ok-soft);
  }
  .preset-card-top {
    display: flex;
    justify-content: space-between;
    align-items: flex-start;
    gap: 10px;
  }
  .preset-name {
    font-size: 13.5px;
    font-weight: 700;
    color: var(--text-primary);
  }
  .preset-count {
    font-weight: 500;
    color: var(--text-faint);
    font-size: 12px;
  }
  .preset-desc {
    font-size: 12px;
    color: var(--text-muted);
    margin-top: 2px;
  }
  .preset-preview {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .preset-mini-tag {
    font-size: 11px;
    color: var(--text-muted);
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    padding: 1px 7px;
    border-radius: var(--radius-pill);
  }
  .preset-more-btn {
    font-size: 11px;
    font-weight: 600;
    color: var(--accent-blue);
    background: var(--accent-blue-soft);
    border: 1px solid #dbe4fe;
    padding: 1px 8px;
    border-radius: var(--radius-pill);
    cursor: pointer;
  }
  .preset-more-btn:hover {
    opacity: 0.85;
  }
  .switch {
    position: relative;
    width: 34px;
    height: 20px;
    border-radius: var(--radius-pill);
    background: var(--switch-off-bg);
    border: none;
    cursor: pointer;
    flex-shrink: 0;
    transition: background 160ms ease;
  }
  .switch::after {
    content: '';
    position: absolute;
    top: 2px;
    left: 2px;
    width: 16px;
    height: 16px;
    border-radius: 50%;
    background: var(--bg-elevated);
    box-shadow: 0 1px 2px rgba(0, 0, 0, 0.18);
    transition: transform 160ms var(--ease-spring);
  }
  .switch.on {
    background: var(--accent-ok);
  }
  .switch.on::after {
    transform: translateX(14px);
  }
  .switch:disabled {
    opacity: 0.6;
    cursor: default;
  }
  .dict-empty {
    padding: 28px 16px;
    text-align: center;
    font-size: 13px;
    color: var(--text-muted);
    background: var(--bg-inset);
    border: 1px dashed var(--border-card);
    border-radius: var(--radius-inner);
  }

  @media (max-width: 680px) {
    .card-title {
      font-size: 15px;
    }
    .dict-head {
      flex-direction: column;
      gap: 6px;
    }
    .subs-grid,
    .presets-grid {
      grid-template-columns: 1fr;
    }
    .sub-card {
      padding: 8px 10px;
    }
  }
</style>
