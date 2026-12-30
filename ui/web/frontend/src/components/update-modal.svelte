<script lang="ts">
import { consumeEscape, pushEscapeLayer } from '../lib/escape-stack.ts'
import { inline, renderMarkdown } from '../lib/markdown'
import { fmtBytes, fmtDateTime, loadSystem, system } from '../lib/system.svelte.ts'
import { copyText, toast } from '../lib/toast.svelte.ts'
import {
  applyUpdate,
  checkUpdate,
  closeUpdateModal,
  recentChangelog,
  skipVersion,
  update,
} from '../lib/update.svelte.ts'

type ReleaseEntry = {
  version: string
  date: string
  body: string
}

const parseChangelog = (raw: string): ReleaseEntry[] => {
  if (!raw) return []
  return raw
    .split(/(?=^## \[)/m)
    .map((block): ReleaseEntry | null => {
      const m = block.match(/^## \[([^\]]+)\](?:\s*-\s*(\S+))?[^\n]*\n?([\s\S]*)$/)
      if (!m) return null
      return { version: m[1].trim(), date: (m[2] || '').trim(), body: m[3].trim() }
    })
    .filter((item): item is ReleaseEntry => item !== null && item.body.length > 0)
}

const changelogEntries = parseChangelog(recentChangelog)

let { recording }: { recording?: boolean } = $props()
let selectedVersion = $state('')

const isRecording = $derived(recording ?? system.snapshot?.recording?.active === true)
const releaseUrl = $derived(update.url || 'https://github.com/guest363/podtekst/releases/latest')

const releases = $derived.by((): ReleaseEntry[] => {
  const list = [...changelogEntries]
  if (update.latest && update.notes) {
    const idx = list.findIndex((r) => r.version === update.latest)
    const entry: ReleaseEntry = {
      version: update.latest,
      date: update.date ? update.date.slice(0, 10) : '',
      body: update.notes,
    }
    if (idx >= 0) list[idx] = entry
    else list.unshift(entry)
  }
  return list.slice(0, 7)
})

const activeRelease = $derived(
  releases.find((r) => r.version === selectedVersion) ?? releases[0] ?? null,
)

// Владелец пропа может не передать состояние записи: читаем его из снимка системы.
$effect(() => {
  if (update.modalOpen && recording === undefined && !system.snapshot) void loadSystem()
})

$effect(() => {
  if (!update.modalOpen) {
    selectedVersion = ''
    return
  }
  if (!selectedVersion || !releases.some((r) => r.version === selectedVersion)) {
    const preferred = update.isNewer ? update.latest : update.current
    selectedVersion =
      releases.find((r) => r.version === preferred)?.version ?? releases[0]?.version ?? ''
  }
})

$effect(() => {
  if (typeof window === 'undefined' || !import.meta.env.DEV) return
  const params = new URLSearchParams(window.location.search)
  if (params.has('update') || window.location.hash === '#update') {
    update.modalOpen = true
    if (!update.latest) {
      update.latest = '0.3.0'
      update.current = '0.2.1'
      update.isNewer = true
      update.date = '2026-11-16T12:00:00Z'
      update.sizeBytes = 84_500_000
      update.notes = `## Что нового в 0.3.0

- **Двухпанельный хаб обновлений**: компактный просмотр истории релизов без огромных шрифтов и растягивания.
- **Автоматические бейджи категорий**: категоризация пунктов списка (новое, исправлено, компоненты).
- **Сдержанная типографика**: уменьшены размеры заголовков, аккуратные служебные ссылки и бейджи.

### Исправления

- **Типографика и стили**: устранён гигантизм шрифтов, заменены все утилитарные классы на чистые стили приложения.
- **Отображение заметок**: карточки изменений с аккуратными отступами и поддержкой форматирования.`
    }
  }
})

// Очистка заметок от универсальных шаблонов установки других ОС и diff-ссылок
const cleanedNotes = $derived.by(() => {
  const raw = activeRelease?.body || update.notes || ''
  if (!raw) return ''
  return raw
    .replace(/(?:^|\n)##?\s*Как обновиться[\s\S]*?(?=\n##\s|$)/gi, '')
    .replace(/Инструкция по установке без подписи ОС:.*$/gim, '')
    .replace(/Полный список изменений:.*$/gim, '')
    .trim()
})

type ParsedNoteItem = {
  badge: 'НОВОЕ' | 'ИСПРАВЛЕНО' | 'КОМПОНЕНТЫ' | 'ОБНОВЛЕНИЕ'
  badgeType: 'ok' | 'warn' | 'neutral' | 'blue'
  title: string
  desc: string
}

type ParsedNotes = {
  intro: string
  items: ParsedNoteItem[]
}

const parsedNotes = $derived.by((): ParsedNotes => {
  if (!cleanedNotes) return { intro: '', items: [] }
  const lines = cleanedNotes.split('\n')
  const intro: string[] = []
  const items: ParsedNoteItem[] = []

  let currentBadge: ParsedNoteItem['badge'] = 'ОБНОВЛЕНИЕ'
  let currentBadgeType: ParsedNoteItem['badgeType'] = 'blue'

  for (const raw of lines) {
    const line = raw.trim()
    if (!line) continue

    const hMatch = line.match(/^#{2,3}\s+(.+)$/)
    if (hMatch) {
      const low = hMatch[1].toLowerCase()
      if (low.includes('нов') || low.includes('добавл')) {
        currentBadge = 'НОВОЕ'
        currentBadgeType = 'ok'
      } else if (low.includes('исправл') || low.includes('почин') || low.includes('баг')) {
        currentBadge = 'ИСПРАВЛЕНО'
        currentBadgeType = 'warn'
      } else if (low.includes('компонент')) {
        currentBadge = 'КОМПОНЕНТЫ'
        currentBadgeType = 'neutral'
      } else {
        currentBadge = 'ОБНОВЛЕНИЕ'
        currentBadgeType = 'blue'
      }
      continue
    }

    const bMatch = line.match(/^[-*]\s+(.+)$/)
    if (bMatch) {
      const rawText = bMatch[1].trim()
      let itemTitle = ''
      let itemDesc = rawText

      const boldMatch = rawText.match(/^\*\*([^*]+?)\*\*[:.]?\s*(.*)$/)
      if (boldMatch) {
        itemTitle = boldMatch[1].trim()
        itemDesc = boldMatch[2].trim()
      } else {
        const colonMatch = rawText.match(/^([^:]{2,35}):\s*(.*)$/)
        if (colonMatch && !rawText.startsWith('http')) {
          itemTitle = colonMatch[1].trim()
          itemDesc = colonMatch[2].trim()
        }
      }

      items.push({
        badge: currentBadge,
        badgeType: currentBadgeType,
        title: itemTitle,
        desc: itemDesc,
      })
      continue
    }

    if (items.length === 0) {
      intro.push(line)
    }
  }

  return {
    intro: intro.join(' '),
    items,
  }
})

const STAGE_LABELS: Record<string, string> = {
  starting: 'Запуск обновления',
  checking: 'Проверка обновления',
  download: 'Скачивание',
  install: 'Установка',
  restart: 'Перезапуск',
  apply: 'Установка',
}

const stageText = (stage: string): string => {
  return STAGE_LABELS[stage] || 'Обновление'
}

const progressSize = (): string => {
  if (update.total > 0) {
    return ` · ${fmtBytes(update.downloaded) || '0 Б'} из ${fmtBytes(update.total)}`
  }
  if (update.downloaded > 0) return ` · скачано ${fmtBytes(update.downloaded)}`
  return ''
}

const retry = (): void => {
  if (update.stage === 'check') void checkUpdate(true, true)
  else void applyUpdate()
}

const copyPullCommand = async (): Promise<void> => {
  const ok = await copyText('git pull && ./run.sh')
  toast(ok ? 'Команда скопирована' : 'Не удалось скопировать', ok ? '' : 'error')
}

const onWindowKey = (e: KeyboardEvent): void => {
  if (update.modalOpen) consumeEscape(e)
}

$effect(() => {
  if (!update.modalOpen) return
  return pushEscapeLayer(closeUpdateModal)
})
</script>

<svelte:window onkeydown={onWindowKey} />

{#if update.modalOpen}
  <div
    class="modal-overlay open"
    role="dialog"
    tabindex="-1"
    aria-modal="true"
    aria-label="Обновление приложения"
    onmousedown={(e) => {
      if (e.target === e.currentTarget) closeUpdateModal()
    }}
  >
    <div class="modal-box update-split-box">
      <div class="modal-top update-split-top">
        <div class="modal-title">Обновление приложения</div>
        <button class="icon-btn" aria-label="Закрыть окно обновления" onclick={closeUpdateModal}>✕</button>
      </div>

      <div class="update-split-body">
        <aside class="update-split-side">
          <div class="side-info-group">
            <div class="side-version-block">
              <div class="side-label">Доступна версия</div>
              <div class="side-version-num">{update.latest || '…'}</div>
              {#if update.isNewer}
                <div class="side-status-pill ok">Готова к установке</div>
              {:else if update.checking}
                <div class="side-status-pill">Проверка…</div>
              {:else}
                <div class="side-status-pill">Установлена</div>
              {/if}
            </div>

            <div class="side-meta-list">
              <div class="side-meta-row">
                <span class="side-meta-key">Текущая</span>
                <span class="side-meta-val">{update.current || '—'}</span>
              </div>
              {#if update.sizeBytes}
                <div class="side-meta-row">
                  <span class="side-meta-key">Размер</span>
                  <span class="side-meta-val">{fmtBytes(update.sizeBytes)}</span>
                </div>
              {/if}
              {#if update.date}
                <div class="side-meta-row">
                  <span class="side-meta-key">Выпуск</span>
                  <span class="side-meta-val">{fmtDateTime(update.date)}</span>
                </div>
              {/if}
              <div class="side-meta-row">
                <span class="side-meta-key">Режим</span>
                <span class="side-meta-val">{update.selfUpdate ? 'AppImage' : 'run.sh'}</span>
              </div>
            </div>

            {#if update.isNewer && !update.selfUpdate && !update.applying}
              <div class="side-cmd-block">
                <div class="side-cmd-label">Обновление сборки:</div>
                <input class="side-cmd-input" readonly value="git pull && ./run.sh" />
                <button class="btn-secondary side-copy-btn" onclick={copyPullCommand}>
                  Скопировать команду
                </button>
              </div>
            {/if}

            {#if update.applying}
              <div class="update-progress">
                <div
                  class="progress-track"
                  role="progressbar"
                  aria-valuenow={update.pct}
                  aria-valuemin="0"
                  aria-valuemax="100"
                  aria-label="Прогресс обновления"
                >
                  <div class="vu-bar" style={`width: ${update.pct}%`}></div>
                </div>
                <div class="help-text">
                  {stageText(update.stage)} — {update.pct}%{progressSize()}
                </div>
                <div class="help-text">
                  После установки приложение перезапустится само.
                </div>
              </div>
            {:else if update.error}
              <div class="help-text error-text" role="alert">
                {update.error}
                {#if update.stage === 'check' && update.retryable}
                  <div>Проверка не удалась. Повторите позже.</div>
                {/if}
              </div>
            {:else if !update.isNewer && !update.checking}
              <div class="help-text">
                Установлена последняя версия {update.current || update.latest || ''}.
              </div>
            {/if}

            {#if isRecording && update.isNewer && update.selfUpdate && !update.applying}
              <div class="help-text warn-text">
                Идёт запись. Остановите её перед обновлением.
              </div>
            {/if}
          </div>

          <div class="side-actions">
            {#if !update.applying}
              {#if update.error && update.retryable}
                <button class="btn-primary side-action-btn" onclick={retry}>Повторить</button>
              {:else if update.isNewer && update.selfUpdate}
                <button class="btn-primary side-action-btn" disabled={isRecording} onclick={() => void applyUpdate()}>
                  Обновить и перезапустить
                </button>
              {:else if update.isNewer}
                <a class="btn-primary side-action-btn" href={releaseUrl} target="_blank" rel="noopener noreferrer">
                  Страница релиза
                </a>
              {:else}
                <button
                  class="btn-secondary side-action-btn"
                  disabled={update.checking}
                  onclick={() => void checkUpdate(true, true)}
                >
                  {update.checking ? 'Проверяю…' : 'Проверить обновления'}
                </button>
              {/if}
              <button class="btn-secondary side-action-btn" onclick={closeUpdateModal}>
                {update.isNewer ? 'Позже' : 'Закрыть'}
              </button>
              {#if update.isNewer && !update.error}
                <div class="side-skip-wrap">
                  {#if update.skippedVersion === update.latest}
                    <button class="skip-btn" onclick={() => void skipVersion(null)}>
                      Вернуть эту версию
                    </button>
                  {:else}
                    <button class="skip-btn" onclick={() => void skipVersion(update.latest)}>
                      Пропустить эту версию
                    </button>
                  {/if}
                </div>
              {/if}
            {/if}
          </div>
        </aside>

        <section class="update-split-main" aria-label="Список изменений">
          <div class="main-header">
            <div class="main-title-row">
              <span class="main-title">
                Что изменилось{activeRelease ? ` в ${activeRelease.version}` : ''}
              </span>
              {#if parsedNotes.items.length > 0}
                <span class="count-badge">{parsedNotes.items.length}</span>
              {/if}
              {#if activeRelease?.date}
                <span class="release-date-tag">{activeRelease.date}</span>
              {/if}
            </div>
            {#if releases.length > 1}
              <div class="version-pills" role="tablist" aria-label="Версии релизов">
                {#each releases as rel (rel.version)}
                  <button
                    type="button"
                    role="tab"
                    aria-selected={activeRelease?.version === rel.version}
                    class="version-pill {activeRelease?.version === rel.version ? 'active' : ''}"
                    onclick={() => (selectedVersion = rel.version)}
                  >
                    {rel.version}
                  </button>
                {/each}
              </div>
            {/if}
            {#if parsedNotes.intro}
              <p class="main-intro">{parsedNotes.intro}</p>
            {/if}
          </div>

          <div class="notes-feed">
            {#if parsedNotes.items.length > 0}
              {#each parsedNotes.items as item}
                <div class="note-card">
                  <div class="note-card-header">
                    <span class="item-badge badge-{item.badgeType}">{item.badge}</span>
                    {#if item.title}
                      <span class="note-card-title">{item.title}</span>
                    {/if}
                  </div>
                  <div class="note-card-desc">
                    {@html inline(item.desc)}
                  </div>
                </div>
              {/each}
            {:else if cleanedNotes}
              <div class="notes-raw md-body">
                {@html renderMarkdown(cleanedNotes)}
              </div>
            {:else}
              <div class="empty-note">
                {#if update.checking}
                  Проверка обновлений…
                {:else}
                  Установлена последняя версия. Заметок нет.
                {/if}
              </div>
            {/if}

            {#if update.notesTruncated}
              <div class="help-text notes-truncated">
                Заметки сокращены. Полный текст — <a class="link-btn" href={releaseUrl} target="_blank" rel="noopener noreferrer">на странице релиза</a>.
              </div>
            {/if}
          </div>
        </section>
      </div>
    </div>
  </div>
{/if}

<style>
  .update-split-box {
    max-width: 760px;
    width: 92vw;
    padding: 0;
    gap: 0;
    overflow: hidden;
  }
  .update-split-top {
    padding: 12px 18px;
    border-bottom: 1px solid var(--border-soft);
  }
  .update-split-top .modal-title {
    font-size: 14px;
    font-weight: 700;
  }
  .update-split-top .icon-btn {
    width: 28px;
    height: 28px;
    font-size: 13px;
  }
  .update-split-body {
    display: grid;
    grid-template-columns: 260px minmax(0, 1fr);
    min-height: 450px;
  }
  .update-split-side {
    background: var(--bg-inset);
    border-right: 1px solid var(--border-soft);
    padding: 16px;
    display: flex;
    flex-direction: column;
    justify-content: space-between;
    gap: 14px;
  }
  .side-info-group {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .side-version-block {
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .side-label {
    font-size: 10px;
    font-weight: 600;
    color: var(--text-muted);
    text-transform: uppercase;
    letter-spacing: 0.04em;
  }
  .side-version-num {
    font-size: 15px;
    font-weight: 700;
    letter-spacing: -0.01em;
    color: var(--text-primary);
  }
  .side-status-pill {
    display: inline-flex;
    align-items: center;
    width: fit-content;
    font-size: 10.5px;
    font-weight: 600;
    color: var(--text-muted);
    background: var(--bg-elevated);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-pill);
    padding: 1px 7px;
    margin-top: 2px;
  }
  .side-status-pill.ok {
    color: var(--accent-ok);
    background: var(--accent-ok-bg);
    border-color: var(--accent-ok-border);
  }
  .side-meta-list {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 11px;
    padding: 10px 0;
    border-top: 1px solid var(--border-card);
    border-bottom: 1px solid var(--border-card);
  }
  .side-meta-row {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    gap: 8px;
  }
  .side-meta-key {
    color: var(--text-muted);
  }
  .side-meta-val {
    font-weight: 600;
    color: var(--text-primary);
  }
  .side-cmd-block {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .side-cmd-label {
    font-size: 10px;
    color: var(--text-muted);
  }
  .side-cmd-input {
    padding: 4px 8px;
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    font-size: 11px;
    font-family: var(--font-mono);
    outline: none;
    background: var(--bg-elevated);
    width: 100%;
    color: var(--text-primary);
    box-sizing: border-box;
  }
  .side-copy-btn {
    align-self: flex-start;
    padding: 3px 8px;
    font-size: 10.5px;
  }
  .side-actions {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding-top: 4px;
  }
  .side-action-btn {
    width: 100%;
    justify-content: center;
    text-align: center;
    padding: 6px 12px;
    font-size: 12px;
    font-weight: 600;
    box-sizing: border-box;
  }
  .side-skip-wrap {
    text-align: center;
    padding-top: 2px;
  }
  .skip-btn {
    border: none;
    background: none;
    padding: 2px 4px;
    font-size: 10.5px;
    color: var(--text-faint);
    cursor: pointer;
    text-decoration: underline;
    text-underline-offset: 2px;
    line-height: 1.2;
    transition: color 120ms ease;
  }
  .skip-btn:hover {
    color: var(--text-muted);
  }
  .update-split-main {
    padding: 14px 18px;
    display: flex;
    flex-direction: column;
    gap: 8px;
    min-width: 0;
    background: var(--bg-elevated);
  }
  .main-header {
    display: flex;
    flex-direction: column;
    gap: 3px;
    padding-bottom: 6px;
    border-bottom: 1px solid var(--border-soft);
  }
  .main-title-row {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .main-title {
    font-size: 13.5px;
    font-weight: 700;
    color: var(--text-primary);
  }
  .release-date-tag {
    margin-left: auto;
    font-size: 11px;
    font-family: var(--font-mono);
    color: var(--text-faint);
  }
  .version-pills {
    display: flex;
    gap: 5px;
    overflow-x: auto;
    padding: 3px 0 2px;
    scrollbar-width: none;
  }
  .version-pills::-webkit-scrollbar {
    display: none;
  }
  .version-pill {
    flex: 0 0 auto;
    border: 1px solid var(--border-card);
    background: var(--bg-elevated);
    color: var(--text-muted);
    font-family: var(--font-mono);
    font-size: 11px;
    font-weight: 600;
    padding: 2px 8px;
    border-radius: var(--radius-pill);
    cursor: pointer;
    transition: all 140ms ease;
  }
  .version-pill:hover {
    background: var(--bg-inset);
    color: var(--text-primary);
  }
  .version-pill.active {
    background: #16233a;
    border-color: #16233a;
    color: #fff;
  }
  .main-intro {
    font-size: 11.5px;
    color: var(--text-muted);
    line-height: 1.4;
  }
  .notes-feed {
    flex: 1;
    overflow-y: auto;
    max-height: 440px;
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding-right: 6px;
  }
  .note-card {
    background: var(--bg-elevated);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    padding: 7px 10px;
    display: flex;
    flex-direction: column;
    gap: 3px;
    transition: border-color 140ms ease;
  }
  .note-card:hover {
    border-color: #cbd5e1;
  }
  .note-card-header {
    display: flex;
    align-items: baseline;
    gap: 6px;
    flex-wrap: wrap;
  }
  .item-badge {
    font-size: 9.5px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    padding: 1px 5px;
    border-radius: 4px;
    line-height: 1.3;
    white-space: nowrap;
  }
  .badge-ok {
    background: var(--accent-ok-bg);
    color: var(--accent-ok);
    border: 1px solid var(--accent-ok-border);
  }
  .badge-warn {
    background: var(--accent-amber-bg);
    color: var(--accent-amber);
    border: 1px solid #d9b45c;
  }
  .badge-neutral {
    background: var(--bg-inset);
    color: var(--text-muted);
    border: 1px solid var(--border-card);
  }
  .badge-blue {
    background: var(--accent-blue-soft);
    color: var(--accent-blue);
    border: 1px solid #b8d0f8;
  }
  .note-card-title {
    font-size: 12px;
    font-weight: 700;
    color: var(--text-primary);
    line-height: 1.35;
  }
  .note-card-desc {
    font-size: 11.5px;
    line-height: 1.45;
    color: var(--text-muted);
  }
  .note-card-desc :global(code) {
    font-family: var(--font-mono);
    font-size: 10.5px;
    background: var(--bg-inset);
    border: 1px solid var(--border-card);
    border-radius: 3px;
    padding: 1px 3px;
    color: var(--text-primary);
  }
  .note-card-desc :global(b),
  .note-card-desc :global(strong) {
    color: var(--text-primary);
    font-weight: 700;
  }
  .notes-raw {
    font-size: 12px;
    line-height: 1.45;
  }
  .notes-truncated {
    padding-top: 4px;
    font-size: 11px;
  }
  .update-progress {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .error-text {
    color: var(--accent-rec);
  }
  .warn-text {
    color: var(--accent-amber);
  }
  @media (max-width: 640px) {
    .update-split-body {
      grid-template-columns: 1fr;
    }
    .update-split-side {
      border-right: none;
      border-bottom: 1px solid var(--border-soft);
    }
  }
</style>
