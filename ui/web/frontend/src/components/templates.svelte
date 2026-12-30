<script lang="ts">
import { onMount } from 'svelte'
import type {
  SummaryPreset,
  SummaryPresetKind,
  SummaryPresetSection,
  SummaryProtocolMode,
  SummaryRole,
  SummaryTemplatePayload,
} from '../lib/api'
import { errText } from '../lib/guards.ts'
import {
  deleteCustomTemplate,
  loadSummarySettings,
  saveCustomTemplate,
  summaryState,
} from '../lib/summary.svelte.ts'
import { SummaryApiError } from '../lib/summary-api.ts'
import { summaryErrorText } from '../lib/summary-ui.ts'
import { toast, toastConfirm } from '../lib/toast.svelte.ts'

type DraftSection = {
  id: string
  title: string
  hint: string
  role: SummaryRole
}

type DraftTemplate = {
  id: string
  kind: SummaryPresetKind
  editable: boolean
  label: string
  short: string
  caution: string
  role: string
  domain: string
  protocolMode: SummaryProtocolMode
  ignoreChatter: boolean
  hideEmpty: boolean
  sensitive: boolean
  sections: DraftSection[]
}

const MAX_SECTIONS = 8

const PROTO_MODES: { value: SummaryProtocolMode; label: string; desc: string }[] = [
  {
    value: 'balanced',
    label: 'Обычный конспект',
    desc: 'Обобщает мысли всех участников на равных. Подходит для рабочих встреч и стендапов.',
  },
  {
    value: 'qa',
    label: 'Интервью / диалог',
    desc: 'Отделяет вопросы ведущего от фактов и ответов собеседника — для SPIN, STAR и консультаций.',
  },
  {
    value: 'strict',
    label: 'Точный протокол',
    desc: 'Минимум пересказа, точные статьи/цифры/дозы + пометка «Черновик» — для суда и медицины.',
  },
]

const CHECK_MODES: { value: SummaryRole; short: string; explain: string }[] = [
  {
    value: 'plain',
    short: 'Обычные факты',
    explain:
      'Выписывает любые факты по теме с опорой на реплики. Надёжный выбор для суда, STAR и SOAP.',
  },
  {
    value: 'status',
    short: 'Статус',
    explain: 'Фиксирует текущее состояние дел или блокеры.',
  },
  {
    value: 'decision',
    short: 'Решения',
    explain: 'В раздел попадёт только пункт, с которым участники явно согласились в разговоре.',
  },
  {
    value: 'task',
    short: 'Задачи',
    explain: 'Ищет действие, исполнителя и дедлайн. Не ставьте для прошлых кейсов в STAR.',
  },
]

const SECTION_HELPERS = [
  'Отдельно зафиксируй позиции каждой стороны',
  'Только со слов клиента / собеседника',
  'Номера статей, даты и суммы сохраняй дословно',
  'Отделяй личный вклад («я») от командного («мы»)',
]

const uid = (prefix: string): string => {
  return `${prefix}_${Math.random().toString(36).slice(2, 8)}`
}

const cleanInput = (raw: string): string => {
  return raw.replace(/#/g, ' ').replace(/\s+/g, ' ').trim()
}

const normalizeTitle = (title: string): string => {
  return cleanInput(title).toLowerCase().replace(/ё/g, 'е')
}

const apiErr = (e: unknown): string => {
  const code = e instanceof SummaryApiError ? e.code : ''
  return summaryErrorText(code, errText(e))
}

const toDraft = (preset: SummaryPreset): DraftTemplate => {
  const details: SummaryPresetSection[] =
    preset.sections_detail && preset.sections_detail.length > 0
      ? preset.sections_detail
      : preset.sections.map((sid) => ({ id: sid, title: sid, role: 'plain' as SummaryRole }))
  return {
    id: preset.id,
    kind: preset.kind ?? 'builtin',
    editable: preset.editable === true,
    label: preset.label,
    short: preset.short || '',
    caution: preset.caution || '',
    role: preset.role || '',
    domain: preset.domain || preset.short || '',
    protocolMode: preset.protocol_mode ?? 'balanced',
    ignoreChatter: preset.ignore_chatter !== false,
    hideEmpty: preset.hide_empty !== false,
    sensitive: preset.sensitive === true,
    sections: details.map((s) => ({
      id: s.id,
      title: s.title,
      hint: s.hint || '',
      role: s.role,
    })),
  }
}

const cloneDraft = (source: DraftTemplate): DraftTemplate => {
  return {
    ...source,
    sections: source.sections.map((s) => ({ ...s })),
  }
}

const toPayload = (source: DraftTemplate): SummaryTemplatePayload => {
  return {
    id: source.id,
    label: source.label.trim(),
    short: source.short.trim(),
    caution: source.caution.trim(),
    role: source.role.trim(),
    domain: source.domain.trim(),
    protocol_mode: source.protocolMode,
    ignore_chatter: source.ignoreChatter,
    hide_empty: source.hideEmpty,
    sensitive: source.sensitive,
    sections: source.sections.map((s) => ({
      id: s.id,
      title: s.title.trim(),
      hint: s.hint.trim(),
      role: s.role,
    })),
  }
}

const kindBadge = (kind?: SummaryPresetKind): string => {
  if (kind === 'custom') return 'мой'
  if (kind === 'methodology') return 'методика'
  return 'эталон'
}

let selectedId = $state('meeting')
let draft = $state<DraftTemplate | null>(null)
let activeSecIdx = $state(0)
let touchedFields = $state<Record<string, boolean>>({})
let dirty = $state(false)
let saveStatus = $state<'idle' | 'saving' | 'saved' | 'error'>('idle')
let saveError = $state('')
let busy = $state(false)
let switching = $state(false)
let liveMessage = $state('')
let previewDialog = $state<HTMLDialogElement | null>(null)
let previewPreset = $state<DraftTemplate | null>(null)
let draggingIdx = $state<number | null>(null)

let saveSeq = 0
let saveTimer: ReturnType<typeof setTimeout> | null = null
let inFlightSave: Promise<boolean> | null = null
let deletingId = ''
let activeDrag: {
  pointerId: number
  fromIdx: number
  listEl: HTMLElement
} | null = null
let outsideDown = false

const presets = $derived(summaryState.presets)
const defaultPresetId = $derived(summaryState.settings?.default_preset ?? null)
const selectedPreset = $derived(presets.find((p) => p.id === selectedId) ?? presets[0] ?? null)

const validationErrors = $derived.by<{ label: string; sectionTitles: Record<string, string> }>(
  () => {
    if (!draft?.editable) return { label: '', sectionTitles: {} }
    const errs: Record<string, string> = {}
    const seen = new Map<string, number>()
    draft.sections.forEach((sec, idx) => {
      const cleaned = cleanInput(sec.title)
      if (!cleaned) {
        errs[sec.id] = 'Укажите заголовок раздела.'
        return
      }
      const norm = normalizeTitle(cleaned)
      const prev = seen.get(norm)
      if (prev !== undefined) {
        errs[sec.id] = 'Названия разделов внутри шаблона должны различаться.'
        const prevSec = draft?.sections[prev]
        if (prevSec && !errs[prevSec.id]) {
          errs[prevSec.id] = 'Названия разделов внутри шаблона должны различаться.'
        }
      } else {
        seen.set(norm, idx)
      }
    })
    return {
      label: cleanInput(draft.label) ? '' : 'Введите название шаблона.',
      sectionTitles: errs,
    }
  },
)

const hasValidationError = $derived(
  Boolean(validationErrors.label) || Object.keys(validationErrors.sectionTitles).length > 0,
)

const announce = (msg: string): void => {
  liveMessage = ''
  requestAnimationFrame(() => {
    liveMessage = msg
  })
}

const syncDraftFromPreset = (preset: SummaryPreset): void => {
  if (saveTimer) {
    clearTimeout(saveTimer)
    saveTimer = null
  }
  selectedId = preset.id
  draft = toDraft(preset)
  activeSecIdx = 0
  touchedFields = {}
  dirty = false
  saveStatus = 'idle'
  saveError = ''
}

$effect(() => {
  if (presets.length === 0) return
  if (!draft || !presets.some((p) => p.id === selectedId)) {
    const target = presets.find((p) => p.id === selectedId) ?? presets[0]
    if (target) syncDraftFromPreset(target)
  }
})

const flushSave = async (targetDraft?: DraftTemplate): Promise<boolean> => {
  if (saveTimer) {
    clearTimeout(saveTimer)
    saveTimer = null
  }
  const source = targetDraft ?? draft
  if (!source?.editable || deletingId === source.id) return true
  const snapshot = cloneDraft(source)
  if (!cleanInput(snapshot.label) || snapshot.sections.length === 0) {
    touchedFields = { ...touchedFields, label: true }
    return false
  }
  const titles = new Set<string>()
  for (const s of snapshot.sections) {
    const norm = normalizeTitle(s.title)
    if (!norm || titles.has(norm)) {
      touchedFields = { ...touchedFields, [`sec:${s.id}`]: true }
      return false
    }
    titles.add(norm)
  }
  const seq = ++saveSeq
  if (draft?.id === snapshot.id) {
    saveStatus = 'saving'
    saveError = ''
  }
  const run = (async (): Promise<boolean> => {
    try {
      const saved = await saveCustomTemplate(toPayload(snapshot))
      if (deletingId === snapshot.id) return false
      if (seq === saveSeq && draft?.id === snapshot.id) {
        draft = {
          ...draft,
          id: saved.id,
          kind: 'custom',
          editable: true,
          short: saved.short || '',
          caution: saved.caution || '',
        }
        dirty = false
        saveStatus = 'saved'
      }
      return true
    } catch (e) {
      if (seq === saveSeq && draft?.id === snapshot.id) {
        saveStatus = 'error'
        saveError = apiErr(e)
      }
      return false
    }
  })()
  inFlightSave = run
  try {
    return await run
  } finally {
    if (inFlightSave === run) inFlightSave = null
  }
}

const scheduleSave = (): void => {
  if (!draft?.editable) return
  dirty = true
  saveStatus = 'idle'
  saveError = ''
  if (saveTimer) clearTimeout(saveTimer)
  if (hasValidationError) return
  saveTimer = setTimeout(() => {
    void flushSave()
  }, 450)
}

const flushIfDirty = async (): Promise<boolean> => {
  if (!draft?.editable) return true
  if (!dirty && !saveTimer) return true
  return await flushSave()
}

const pickTemplate = async (preset: SummaryPreset): Promise<void> => {
  if (preset.id === selectedId || switching || busy) return
  switching = true
  try {
    const ok = await flushIfDirty()
    if (!ok) return
    syncDraftFromPreset(preset)
  } finally {
    switching = false
  }
}

const createBlankTemplate = async (): Promise<void> => {
  if (busy || switching) return
  busy = true
  try {
    const ok = await flushIfDirty()
    if (!ok) return
    const customCount = presets.filter((p) => p.kind === 'custom').length + 1
    const payload: SummaryTemplatePayload = {
      label: `Новый шаблон ${customCount}`,
      short: '',
      domain: 'Ключевые факты и следующие шаги разговора.',
      protocol_mode: 'balanced',
      ignore_chatter: true,
      hide_empty: true,
      sections: [
        {
          id: uid('sec'),
          title: 'Главное',
          hint: 'Ключевые факты по сути разговора',
          role: 'plain',
        },
        {
          id: uid('sec'),
          title: 'Следующие шаги',
          hint: 'Поручения, ответственные и сроки',
          role: 'task',
        },
      ],
    }
    const created = await saveCustomTemplate(payload)
    syncDraftFromPreset(created)
    saveStatus = 'saved'
    announce(`Создан шаблон «${created.label}»`)
  } catch (e) {
    toast(apiErr(e), 'error')
  } finally {
    busy = false
  }
}

const forkCurrentTemplate = async (): Promise<void> => {
  if (!draft || busy || switching) return
  busy = true
  try {
    const ok = await flushIfDirty()
    if (!ok) return
    const payload = toPayload(draft)
    delete payload.id
    payload.short = ''
    payload.caution = ''
    payload.label = `${draft.label.trim()} (мой)`.slice(0, 80)
    if (!draft.editable) {
      payload.sections = payload.sections.map((s) => ({ ...s, id: uid('sec') }))
    }
    const created = await saveCustomTemplate(payload)
    syncDraftFromPreset(created)
    saveStatus = 'saved'
    toast(`Копия «${created.label}» готова к настройке`)
    announce(`Создана копия шаблона «${created.label}»`)
  } catch (e) {
    toast(apiErr(e), 'error')
  } finally {
    busy = false
  }
}

const confirmDeleteTemplate = (): void => {
  if (!draft?.editable || busy) return
  const target = cloneDraft(draft)
  toastConfirm(`Удалить шаблон «${target.label}»?`, 'Удалить', () => {
    if (busy) return
    busy = true
    deletingId = target.id
    if (selectedId === target.id && saveTimer) {
      clearTimeout(saveTimer)
      saveTimer = null
    }
    void (async () => {
      // Дожидаемся текущего автосохранения до DELETE, иначе поздний POST воскресит удалённый шаблон.
      if (inFlightSave) await inFlightSave.catch(() => {})
      try {
        await deleteCustomTemplate(target.id)
        if (selectedId === target.id) {
          const fallback = summaryState.presets[0]
          if (fallback) syncDraftFromPreset(fallback)
          else draft = null
        }
        toast('Шаблон удалён')
        announce(`Шаблон «${target.label}» удалён`)
      } catch (e) {
        toast(apiErr(e), 'error')
      } finally {
        deletingId = ''
        busy = false
      }
    })()
  })
}

const setProtocolMode = (mode: SummaryProtocolMode): void => {
  if (!draft?.editable) return
  draft.protocolMode = mode
  draft.sensitive = mode === 'strict'
  draft.caution = ''
  scheduleSave()
}

const setSectionRole = (role: SummaryRole): void => {
  if (!draft?.editable) return
  const sec = draft.sections[activeSecIdx]
  if (!sec) return
  sec.role = role
  scheduleSave()
}

const addSection = (): void => {
  if (!draft?.editable || draft.sections.length >= MAX_SECTIONS) return
  const used = new Set(draft.sections.map((s) => normalizeTitle(s.title)))
  let nextNum = 1
  while (used.has(`раздел ${nextNum}`)) nextNum += 1
  draft.sections.push({
    id: uid('sec'),
    title: `Раздел ${nextNum}`,
    hint: '',
    role: 'plain',
  })
  activeSecIdx = draft.sections.length - 1
  scheduleSave()
}

const moveSection = (idx: number, dir: -1 | 1): void => {
  if (!draft?.editable) return
  const to = idx + dir
  if (to < 0 || to >= draft.sections.length) return
  const [moved] = draft.sections.splice(idx, 1)
  if (!moved) return
  draft.sections.splice(to, 0, moved)
  activeSecIdx = to
  announce(`Раздел «${moved.title}» перемещён на позицию ${to + 1}`)
  scheduleSave()
}

const removeSection = (idx: number): void => {
  if (!draft?.editable || draft.sections.length <= 1) return
  const [removed] = draft.sections.splice(idx, 1)
  activeSecIdx = Math.max(0, Math.min(idx, draft.sections.length - 1))
  if (removed) announce(`Раздел «${removed.title}» удалён`)
  scheduleSave()
}

const applyQuickPhrase = (phrase: string): void => {
  if (!draft?.editable) return
  const sec = draft.sections[activeSecIdx]
  if (!sec) return
  sec.hint = phrase
  scheduleSave()
}

const openPreview = async (): Promise<void> => {
  if (!draft) return
  await flushIfDirty()
  previewPreset = cloneDraft(draft)
  previewDialog?.showModal()
}

const closePreview = (): void => {
  previewDialog?.close()
}

const onDragHandleDown = (e: PointerEvent, idx: number): void => {
  if (!draft?.editable || e.button !== 0) return
  const handle = e.currentTarget
  if (!(handle instanceof HTMLElement)) return
  const listEl = handle.closest('.sec-nav-list')
  if (!(listEl instanceof HTMLElement)) return
  e.preventDefault()
  activeDrag = { pointerId: e.pointerId, fromIdx: idx, listEl }
  draggingIdx = idx
  handle.setPointerCapture(e.pointerId)
}

const onDragHandleUp = (e: PointerEvent): void => {
  if (!activeDrag || e.pointerId !== activeDrag.pointerId) return
  const { fromIdx, listEl } = activeDrag
  const siblings = [...listEl.querySelectorAll<HTMLElement>('.sec-nav-item')]
  let targetIdx = siblings.length
  for (let i = 0; i < siblings.length; i++) {
    const r = siblings[i].getBoundingClientRect()
    if (e.clientY < r.top + r.height / 2) {
      targetIdx = i
      break
    }
  }
  activeDrag = null
  draggingIdx = null
  if (draft?.editable && targetIdx !== fromIdx && targetIdx !== fromIdx + 1) {
    const [moved] = draft.sections.splice(fromIdx, 1)
    if (moved) {
      const insertAt = targetIdx > fromIdx ? targetIdx - 1 : targetIdx
      draft.sections.splice(insertAt, 0, moved)
      activeSecIdx = insertAt
      announce(`Раздел «${moved.title}» перемещён на позицию ${insertAt + 1}`)
      scheduleSave()
    }
  }
}

const onDragHandleCancel = (e: PointerEvent): void => {
  if (!activeDrag || e.pointerId !== activeDrag.pointerId) return
  activeDrag = null
  draggingIdx = null
}

const isOutsideDialog = (e: PointerEvent, dlg: HTMLDialogElement): boolean => {
  const r = dlg.getBoundingClientRect()
  return e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom
}

const onDialogPointerDown = (e: PointerEvent): void => {
  if (!previewDialog) return
  outsideDown = isOutsideDialog(e, previewDialog)
}

const onDialogPointerUp = (e: PointerEvent): void => {
  if (!previewDialog || 'closedBy' in HTMLDialogElement.prototype) return
  if (outsideDown && isOutsideDialog(e, previewDialog)) closePreview()
}

const sampleLineFor = (sec: DraftSection, idx: number): string => {
  if (sec.role === 'task') {
    return 'Подготовить и согласовать документ; Кто: Исполнитель; Срок: к пятнице'
  }
  if (sec.role === 'decision') {
    return 'Стороны согласовали переход на следующий этап с понедельника'
  }
  if (sec.role === 'status') {
    return 'Текущий этап завершён, открытых технических блокеров нет'
  }
  return idx === 0
    ? 'Ключевая позиция или факт по теме раздела строго со слов участников.'
    : 'Зафиксированные детали, цифры и аргументы из реплик стенограммы.'
}

onMount(() => {
  void loadSummarySettings().catch(() => {})
  return () => {
    if (saveTimer) {
      clearTimeout(saveTimer)
      saveTimer = null
    }
    if (draft?.editable && dirty && !hasValidationError) {
      void flushSave(cloneDraft(draft))
    }
  }
})
</script>

<div class={["tpl-workspace", { "tpl-dragging": draggingIdx !== null }]}>
  <aside class="catalog-col" aria-label="Каталог шаблонов">
    <div class="catalog-head">
      <h1 class="catalog-title">Шаблоны</h1>
      <button
        type="button"
        class="icon-action-btn"
        disabled={busy || switching}
        title="Создать новый шаблон"
        aria-label="Создать новый шаблон"
        onclick={() => void createBlankTemplate()}
      >
        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" aria-hidden="true">
          <path d="M12 5v14M5 12h14" />
        </svg>
      </button>
    </div>

    <div class="catalog-list">
      {#each presets as item (item.id)}
        <button
          type="button"
          class={["cat-item", { selected: selectedPreset?.id === item.id }]}
          aria-current={selectedPreset?.id === item.id ? 'true' : undefined}
          onclick={() => void pickTemplate(item)}
        >
          <span class="cat-item-top">
            <span class="cat-item-name">{item.label}</span>
            {#if defaultPresetId === item.id}
              <span class="cat-default-dot" title="Шаблон по умолчанию" aria-label="По умолчанию"></span>
            {/if}
          </span>
          <span class="cat-item-meta">{kindBadge(item.kind)} · {item.sections.length} разд.</span>
        </button>
      {/each}
      {#if presets.length === 0}
        <p class="empty-note">Загрузка шаблонов…</p>
      {/if}
    </div>
  </aside>

  <section class="editor-surface" aria-label="Настройка шаблона">
    {#if draft}
      {const editable = $derived(draft.editable)}
      {const secIdx = $derived(Math.min(activeSecIdx, Math.max(0, draft.sections.length - 1)))}
      {const sec = $derived(draft.sections[secIdx])}
      {const labelInvalid = $derived(editable && Boolean(touchedFields.label && validationErrors.label))}
      {const secTitleKey = $derived(sec ? `sec:${sec.id}` : '')}
      {const secTitleInvalid = $derived(editable && Boolean(sec && (touchedFields[secTitleKey] || saveStatus === 'error') && validationErrors.sectionTitles[sec.id]))}

      <header class="tpl-header">
        <div class="tpl-header-meta">
          <h2 class="tpl-header-title">{draft.label || 'Без названия'}</h2>
          <div class="tpl-status-line">
            <span>
              {draft.kind === 'custom'
                ? 'Пользовательский шаблон'
                : draft.kind === 'methodology'
                  ? 'Методика'
                  : 'Эталонный шаблон'}
            </span>
            {#if editable}
              {#if saveStatus === 'saving'}
                <span class="tpl-save-note">· Сохранение…</span>
              {:else if saveStatus === 'saved'}
                <span class="tpl-save-note ok">· Сохранено</span>
              {:else if saveStatus === 'error'}
                <span class="tpl-save-note err">· {saveError}</span>
              {/if}
            {:else}
              <span>
                · Чтобы менять разделы,
                <button
                  type="button"
                  class="btn-link"
                  disabled={busy}
                  onclick={() => void forkCurrentTemplate()}
                >
                  создайте свою копию
                </button>
              </span>
            {/if}
          </div>
        </div>

        <div class="tpl-header-actions">
          <button type="button" class="btn-secondary" onclick={() => void openPreview()}>
            Пример результата
          </button>
          {#if !editable}
            <button
              type="button"
              class="btn-primary"
              disabled={busy}
              onclick={() => void forkCurrentTemplate()}
            >
              Копировать и править
            </button>
          {:else}
            <button
              type="button"
              class="rec-delete-icon"
              disabled={busy}
              title="Удалить шаблон"
              aria-label={`Удалить шаблон «${draft.label}»`}
              onclick={confirmDeleteTemplate}
            >
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <path d="M4 7h16M9 7V4h6v3M7 7l1 13h8l1-13M10 11v6M14 11v6" />
              </svg>
            </button>
          {/if}
        </div>
      </header>

      <div class="tpl-fields-row">
        <div>
          <label class="field-label" for="tpl-name-input">Название шаблона</label>
          <input
            id="tpl-name-input"
            class="input-clean"
            type="text"
            maxlength="80"
            disabled={!editable}
            value={draft.label}
            aria-invalid={labelInvalid ? 'true' : 'false'}
            aria-describedby={labelInvalid ? 'tpl-name-err' : undefined}
            oninput={(e) => {
              if (!draft || !editable) return
              draft.label = e.currentTarget.value
              scheduleSave()
            }}
            onblur={() => {
              touchedFields = { ...touchedFields, label: true }
              if ((dirty || saveTimer) && !hasValidationError) void flushSave()
            }}
          />
          {#if labelInvalid}
            <p id="tpl-name-err" class="field-error">{validationErrors.label}</p>
          {/if}
        </div>

        <div>
          <label class="field-label" for="tpl-domain-input">Назначение (1 фраза)</label>
          <input
            id="tpl-domain-input"
            class="input-clean"
            type="text"
            maxlength="260"
            disabled={!editable}
            value={draft.domain}
            oninput={(e) => {
              if (!draft || !editable) return
              draft.domain = e.currentTarget.value
              draft.short = ''
              scheduleSave()
            }}
            onblur={() => {
              if (editable && (dirty || saveTimer) && !hasValidationError) void flushSave()
            }}
          />
        </div>
      </div>

      <div>
        <span class="field-label">Формат и точность фиксации</span>
        <div class="seg-bar" role="group" aria-label="Формат и точность фиксации">
          {#each PROTO_MODES as mode (mode.value)}
            <button
              type="button"
              class={["seg-item", { active: draft.protocolMode === mode.value }]}
              aria-pressed={draft.protocolMode === mode.value}
              disabled={!editable}
              onclick={() => setProtocolMode(mode.value)}
            >
              {mode.label}
            </button>
          {/each}
        </div>
        <p class="faint-note" style="margin-top: 6px;">
          {PROTO_MODES.find((m) => m.value === draft?.protocolMode)?.desc ?? ''}
        </p>
      </div>

      <div class="split-inspector">
        <div>
          <div class="sec-col-head">
            <span class="sec-col-title">Разделы ({draft.sections.length})</span>
            {#if editable && draft.sections.length < MAX_SECTIONS}
              <button
                type="button"
                class="icon-action-btn"
                title="Добавить раздел"
                aria-label="Добавить раздел"
                onclick={addSection}
              >
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" aria-hidden="true">
                  <path d="M12 5v14M5 12h14" />
                </svg>
              </button>
            {/if}
          </div>

          <div class="sec-nav-list">
            {#each draft.sections as item, idx (item.id)}
              <div
                class={["sec-nav-item", { active: idx === secIdx, dragging: idx === draggingIdx }]}
              >
                {#if editable}
                  <button
                    type="button"
                    class="sec-drag-handle"
                    aria-label={`Перетащить «${item.title}»`}
                    onpointerdown={(e) => onDragHandleDown(e, idx)}
                    onpointerup={onDragHandleUp}
                    onpointercancel={onDragHandleCancel}
                    onlostpointercapture={onDragHandleCancel}
                  >
                    <svg width="12" height="12" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                      <circle cx="5.5" cy="3.5" r="1.2" />
                      <circle cx="10.5" cy="3.5" r="1.2" />
                      <circle cx="5.5" cy="8" r="1.2" />
                      <circle cx="10.5" cy="8" r="1.2" />
                      <circle cx="5.5" cy="12.5" r="1.2" />
                      <circle cx="10.5" cy="12.5" r="1.2" />
                    </svg>
                  </button>
                {/if}
                <button
                  type="button"
                  class="sec-nav-btn"
                  aria-current={idx === secIdx ? 'true' : undefined}
                  onclick={() => {
                    activeSecIdx = idx
                  }}
                >
                  {idx + 1}. {item.title || 'Без названия'}
                </button>
              </div>
            {/each}
          </div>
        </div>

        {#if sec}
          <div class="sec-inspector-pane">
            <div class="sec-inspector-head">
              <strong class="sec-inspector-counter">
                Раздел {secIdx + 1} из {draft.sections.length}
              </strong>
              {#if editable}
                <div class="sec-move-actions">
                  <button
                    type="button"
                    class="icon-ghost-btn"
                    title="Выше"
                    aria-label="Переместить выше"
                    disabled={secIdx === 0}
                    onclick={() => moveSection(secIdx, -1)}
                  >
                    <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.3" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                      <polyline points="18 15 12 9 6 15" />
                    </svg>
                  </button>
                  <button
                    type="button"
                    class="icon-ghost-btn"
                    title="Ниже"
                    aria-label="Переместить ниже"
                    disabled={secIdx === draft.sections.length - 1}
                    onclick={() => moveSection(secIdx, 1)}
                  >
                    <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.3" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                      <polyline points="6 9 12 15 18 9" />
                    </svg>
                  </button>
                  {#if draft.sections.length > 1}
                    <button
                      type="button"
                      class="rec-delete-icon"
                      title="Удалить раздел"
                      aria-label={`Удалить раздел «${sec.title}»`}
                      onclick={() => removeSection(secIdx)}
                    >
                      <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                        <path d="M4 7h16M9 7V4h6v3M7 7l1 13h8l1-13M10 11v6M14 11v6" />
                      </svg>
                    </button>
                  {/if}
                </div>
              {/if}
            </div>

            <div>
              <label class="field-label" for={`sec-title-${sec.id}`}>Заголовок раздела в итогах</label>
              <input
                id={`sec-title-${sec.id}`}
                class="input-clean"
                type="text"
                maxlength="60"
                disabled={!editable}
                value={sec.title}
                aria-invalid={secTitleInvalid ? 'true' : 'false'}
                aria-describedby={secTitleInvalid ? `sec-title-err-${sec.id}` : undefined}
                oninput={(e) => {
                  if (!draft || !editable) return
                  sec.title = e.currentTarget.value
                  scheduleSave()
                }}
                onblur={() => {
                  touchedFields = { ...touchedFields, [secTitleKey]: true }
                  if ((dirty || saveTimer) && !hasValidationError) void flushSave()
                }}
              />
              {#if secTitleInvalid}
                <p id={`sec-title-err-${sec.id}`} class="field-error">
                  {validationErrors.sectionTitles[sec.id]}
                </p>
              {/if}
            </div>

            <div>
              <label class="field-label" for={`sec-hint-${sec.id}`}>
                Что выписывать сюда (можно уточнить сторону или правило)
              </label>
              <textarea
                id={`sec-hint-${sec.id}`}
                class="input-clean"
                rows="3"
                maxlength="600"
                disabled={!editable}
                value={sec.hint}
                oninput={(e) => {
                  if (!draft || !editable) return
                  sec.hint = e.currentTarget.value
                  scheduleSave()
                }}
                onblur={() => {
                  if (editable && (dirty || saveTimer) && !hasValidationError) void flushSave()
                }}
              ></textarea>
              {#if editable}
                <div class="quick-phrases">
                  {#each SECTION_HELPERS as phrase (phrase)}
                    <button
                      type="button"
                      class="phrase-insert"
                      onclick={() => applyQuickPhrase(phrase)}
                    >
                      + {phrase}
                    </button>
                  {/each}
                </div>
              {/if}
            </div>

            <div>
              <span class="field-label">Как проверять пункты раздела</span>
              <div class="seg-bar" role="group" aria-label="Как проверять пункты раздела">
                {#each CHECK_MODES as mode (mode.value)}
                  <button
                    type="button"
                    class={["seg-item", { active: sec.role === mode.value }]}
                    aria-pressed={sec.role === mode.value}
                    disabled={!editable}
                    onclick={() => setSectionRole(mode.value)}
                  >
                    {mode.short}
                  </button>
                {/each}
              </div>
              <p class="faint-note" style="margin-top: 6px;">
                {CHECK_MODES.find((m) => m.value === sec.role)?.explain ?? ''}
              </p>
            </div>

            <details class="tpl-advanced">
              <summary class="tpl-advanced-summary">
                Дополнительно: фильтр оргшума и пустые разделы
              </summary>
              <div class="tpl-advanced-body">
                <label class="toggle-row" for="tpl-toggle-chatter">
                  <span class="toggle-label">Пропускать приветствия и оргвопросы</span>
                  <input
                    id="tpl-toggle-chatter"
                    class="visually-hidden"
                    type="checkbox"
                    disabled={!editable}
                    checked={draft.ignoreChatter}
                    onchange={(e) => {
                      if (!draft || !editable) return
                      draft.ignoreChatter = e.currentTarget.checked
                      scheduleSave()
                    }}
                  />
                  <span class="switch-track" aria-hidden="true"></span>
                </label>

                <label class="toggle-row" for="tpl-toggle-empty">
                  <span class="toggle-label">Прятать разделы, если в записи о них не говорили</span>
                  <input
                    id="tpl-toggle-empty"
                    class="visually-hidden"
                    type="checkbox"
                    disabled={!editable}
                    checked={draft.hideEmpty}
                    onchange={(e) => {
                      if (!draft || !editable) return
                      draft.hideEmpty = e.currentTarget.checked
                      scheduleSave()
                    }}
                  />
                  <span class="switch-track" aria-hidden="true"></span>
                </label>
              </div>
            </details>
          </div>
        {/if}
      </div>
    {/if}
  </section>

  <!-- SAFETY: атрибут HTMLDialogElement closedby пока отсутствует в lib.dom.d.ts -->
  <dialog
    class="pt-dialog"
    bind:this={previewDialog}
    aria-labelledby="tpl-preview-title"
    {...({ closedby: 'any' } as Record<string, string>)}
    onpointerdown={onDialogPointerDown}
    onpointerup={onDialogPointerUp}
  >
    {#if previewPreset}
      <div class="dialog-head">
        <h2 id="tpl-preview-title" class="dialog-title">
          Как итоги «{previewPreset.label}» выглядят в записи
        </h2>
        <button
          type="button"
          class="icon-ghost-btn"
          aria-label="Закрыть пример"
          onclick={closePreview}
        >
          <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" aria-hidden="true">
            <path d="M18 6L6 18M6 6l12 12" />
          </svg>
        </button>
      </div>
      <p class="faint-note" style="margin-bottom: 12px;">
        Формат: <strong>{PROTO_MODES.find((m) => m.value === previewPreset?.protocolMode)?.label ?? ''}</strong>{previewPreset.sensitive || previewPreset.protocolMode === 'strict' ? ' · С пометкой «Черновик»' : ''}.
      </p>
      <div class="dialog-sections">
        {#each previewPreset.sections as s, i (s.id)}
          <div>
            <div class="dialog-sec-title">{s.title || 'Без названия'}</div>
            <div class="faint-note">• {sampleLineFor(s, i)}</div>
          </div>
        {/each}
      </div>
    {/if}
  </dialog>

  <div class="visually-hidden" aria-live="polite">{liveMessage}</div>
</div>

<style>
  .tpl-workspace {
    --bg-active: #edf3ff;
    display: grid;
    grid-template-columns: 248px minmax(0, 1fr);
    min-height: 100%;
    background: var(--bg-canvas);
  }
  .tpl-workspace.tpl-dragging,
  .tpl-workspace.tpl-dragging * {
    cursor: grabbing !important;
  }

  .catalog-col {
    border-right: 1px solid var(--border-soft);
    padding: 16px 12px;
    display: flex;
    flex-direction: column;
    gap: 10px;
    background: var(--bg-inset);
  }
  .catalog-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0 4px;
  }
  .catalog-title {
    font-size: 15px;
    font-weight: 800;
    color: var(--text-primary);
  }
  .catalog-list {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .cat-item {
    width: 100%;
    text-align: left;
    border: 0;
    border-radius: var(--radius-inner);
    background: transparent;
    padding: 8px 10px;
    font: inherit;
    cursor: pointer;
    display: flex;
    flex-direction: column;
    gap: 1px;
    transition: background 120ms ease;
  }
  .cat-item:hover {
    background: var(--border-soft);
  }
  .cat-item.selected {
    background: var(--bg-active);
  }
  .cat-item.selected .cat-item-name {
    color: var(--accent-blue);
  }
  .cat-item-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
  }
  .cat-item-name {
    font-size: 13px;
    font-weight: 700;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .cat-default-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--accent-ok);
    flex-shrink: 0;
  }
  .cat-item-meta {
    font-size: 12px;
    color: var(--text-faint);
  }
  .cat-item.selected .cat-item-meta {
    color: var(--text-muted);
  }

  .editor-surface {
    padding: 20px 24px;
    display: flex;
    flex-direction: column;
    gap: 16px;
    min-width: 0;
    background: var(--bg-canvas);
  }
  .tpl-header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
    padding-bottom: 14px;
    border-bottom: 1px solid var(--border-soft);
  }
  .tpl-header-meta {
    min-width: 0;
    flex: 1 1 220px;
  }
  .tpl-header-title {
    font-size: 18px;
    font-weight: 800;
    letter-spacing: -0.02em;
    color: var(--text-primary);
    overflow-wrap: anywhere;
  }
  .tpl-status-line {
    font-size: 12px;
    color: var(--text-muted);
    margin-top: 3px;
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .tpl-save-note.ok {
    color: var(--accent-ok);
    font-weight: 600;
  }
  .tpl-save-note.err {
    color: var(--accent-rec);
    font-weight: 600;
  }
  .tpl-header-actions {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }

  .tpl-fields-row {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
    gap: 14px;
  }
  .field-label {
    display: block;
    font-size: 12px;
    font-weight: 600;
    color: var(--text-muted);
    margin-bottom: 5px;
  }
  .input-clean {
    width: 100%;
    font: inherit;
    font-size: 13px;
    color: var(--text-primary);
    background: var(--bg-elevated);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    padding: 7px 10px;
    outline: none;
  }
  textarea.input-clean {
    min-height: 72px;
    line-height: 1.45;
    resize: vertical;
  }
  .input-clean:focus {
    border-color: var(--accent-blue);
    box-shadow: 0 0 0 3px rgba(36, 86, 198, 0.1);
  }
  .input-clean[aria-invalid='true'] {
    border-color: var(--accent-rec);
  }
  .input-clean:disabled {
    background: var(--bg-inset);
    color: var(--text-muted);
    border-color: var(--border-soft);
  }
  .field-error {
    margin-top: 4px;
    font-size: 12px;
    color: var(--accent-rec);
    font-weight: 600;
  }

  .split-inspector {
    display: grid;
    grid-template-columns: 236px minmax(0, 1fr);
    gap: 24px;
    align-items: start;
    border-top: 1px solid var(--border-soft);
    padding-top: 16px;
  }
  .sec-col-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    margin-bottom: 8px;
  }
  .sec-col-title {
    font-size: 12.5px;
    font-weight: 800;
    color: var(--text-primary);
  }
  .sec-nav-list {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .sec-nav-item {
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 6px 8px;
    border-radius: var(--radius-inner);
    transition: background 120ms ease;
  }
  .sec-nav-item:hover {
    background: var(--bg-inset);
  }
  .sec-nav-item.active {
    background: var(--bg-active);
  }
  .sec-nav-item.active .sec-nav-btn {
    color: var(--accent-blue);
    font-weight: 700;
  }
  .sec-nav-item.dragging {
    opacity: 0.55;
    background: var(--bg-active);
  }
  .sec-drag-handle {
    border: 0;
    background: transparent;
    color: var(--text-faint);
    cursor: grab;
    padding: 2px;
    border-radius: 4px;
    display: inline-flex;
    -webkit-user-select: none;
    user-select: none;
    touch-action: none;
    opacity: 0.65;
  }
  .sec-nav-item:hover .sec-drag-handle,
  .sec-drag-handle:focus-visible {
    opacity: 1;
  }
  .sec-nav-btn {
    border: 0;
    background: transparent;
    font: inherit;
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text-primary);
    text-align: left;
    flex: 1;
    min-width: 0;
    cursor: pointer;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .sec-inspector-pane {
    display: flex;
    flex-direction: column;
    gap: 14px;
    min-width: 0;
  }
  .sec-inspector-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding-bottom: 8px;
    border-bottom: 1px solid var(--border-soft);
  }
  .sec-inspector-counter {
    font-size: 13.5px;
    color: var(--text-primary);
  }
  .sec-move-actions {
    display: flex;
    align-items: center;
    gap: 2px;
  }

  .icon-action-btn {
    width: 28px;
    height: 28px;
    border: 1px solid var(--border-card);
    border-radius: var(--radius-sm);
    background: var(--bg-elevated);
    color: var(--text-muted);
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    transition: background 140ms ease, color 140ms ease, border-color 140ms ease;
  }
  .icon-action-btn:hover:not(:disabled) {
    background: var(--bg-inset);
    color: var(--accent-blue);
    border-color: #cbd5e1;
  }
  .icon-action-btn:disabled {
    opacity: 0.35;
    cursor: default;
  }
  .icon-ghost-btn {
    width: 28px;
    height: 28px;
    border: 0;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-faint);
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    opacity: 0.65;
    transition: opacity 140ms ease, color 140ms ease, background 140ms ease;
  }
  .icon-ghost-btn:hover:not(:disabled) {
    opacity: 1;
    background: var(--bg-inset);
    color: var(--text-primary);
  }
  .icon-ghost-btn:disabled {
    opacity: 0.28;
    cursor: default;
  }
  .tpl-workspace :global(.rec-delete-icon:disabled) {
    opacity: 0.25;
    cursor: default;
  }

  .btn-link {
    border: 0;
    background: transparent;
    color: var(--accent-blue);
    font: inherit;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    padding: 0;
    list-style: none;
  }
  .btn-link:hover {
    text-decoration: underline;
  }
  .faint-note {
    font-size: 12px;
    color: var(--text-faint);
    line-height: 1.45;
  }
  .quick-phrases {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 10px;
    margin-top: 6px;
  }
  .phrase-insert {
    border: 0;
    background: transparent;
    padding: 2px 0;
    font: inherit;
    font-size: 12px;
    color: var(--text-faint);
    cursor: pointer;
    text-align: left;
  }
  .phrase-insert:hover {
    color: var(--accent-blue);
    text-decoration: underline;
  }

  .tpl-advanced {
    overflow: hidden;
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    background: var(--bg-inset);
  }
  .tpl-advanced-summary {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 12px;
    list-style: none;
    user-select: none;
    cursor: pointer;
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text-muted);
    transition: background 140ms ease, color 140ms ease;
  }
  .tpl-advanced-summary::-webkit-details-marker {
    display: none;
  }
  .tpl-advanced-summary::marker {
    content: '';
  }
  .tpl-advanced-summary::before {
    content: '';
    flex: none;
    width: 6px;
    height: 6px;
    border-right: 1.5px solid var(--text-faint);
    border-bottom: 1.5px solid var(--text-faint);
    transform: rotate(-45deg);
    transition: transform 140ms var(--ease-spring), border-color 140ms ease;
  }
  .tpl-advanced[open] > .tpl-advanced-summary::before {
    transform: rotate(45deg);
  }
  .tpl-advanced-summary:hover {
    background: var(--border-soft);
    color: var(--text-primary);
  }
  .tpl-advanced-summary:hover::before {
    border-color: var(--text-muted);
  }
  .tpl-advanced-summary:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: -2px;
    border-radius: inherit;
  }
  .tpl-advanced-body {
    padding: 0 12px 10px;
  }
  .toggle-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding: 7px 0;
    cursor: pointer;
  }
  .toggle-label {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text-primary);
  }
  .switch-track {
    width: 34px;
    height: 20px;
    border-radius: 999px;
    background: var(--switch-off-bg);
    position: relative;
    flex-shrink: 0;
    transition: background 140ms ease;
  }
  .switch-track::after {
    content: '';
    position: absolute;
    top: 3px;
    left: 3px;
    width: 14px;
    height: 14px;
    border-radius: 50%;
    background: var(--bg-elevated);
    box-shadow: 0 1px 2px rgba(15, 30, 51, 0.25);
    transition: transform 140ms ease;
  }
  input:checked + .switch-track {
    background: var(--accent-ok);
  }
  input:checked + .switch-track::after {
    transform: translateX(14px);
  }
  input:focus-visible + .switch-track {
    outline: 2px solid var(--accent-blue);
    outline-offset: 2px;
  }
  .visually-hidden {
    position: absolute;
    clip-path: inset(50%);
    overflow: hidden;
    width: 1px;
    height: 1px;
    margin: -1px;
    padding: 0;
    border: 0;
    white-space: nowrap;
  }

  dialog.pt-dialog {
    margin: auto;
    border: 1px solid var(--border-card);
    border-radius: var(--radius-card);
    padding: 20px 22px;
    max-width: 640px;
    width: calc(100vw - 32px);
    background: var(--bg-elevated);
    color: var(--text-primary);
    box-shadow: var(--shadow-modal);
  }
  dialog.pt-dialog:modal {
    overscroll-behavior: contain;
  }
  dialog.pt-dialog::backdrop {
    background: rgba(15, 30, 51, 0.45);
    backdrop-filter: blur(3px);
    overflow: hidden;
    overscroll-behavior: contain;
  }
  .dialog-head {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 10px;
    margin-bottom: 8px;
  }
  .dialog-title {
    font-size: 15.5px;
    font-weight: 800;
    color: var(--text-primary);
    overflow-wrap: anywhere;
  }
  .dialog-sections {
    border-top: 1px solid var(--border-soft);
    padding-top: 12px;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .dialog-sec-title {
    font-size: 13px;
    font-weight: 800;
    color: var(--text-primary);
    margin-bottom: 2px;
  }

  @media (max-width: 960px) {
    .tpl-workspace,
    .split-inspector {
      grid-template-columns: 1fr;
    }
    .catalog-col {
      border-right: 0;
      border-bottom: 1px solid var(--border-soft);
    }
  }
</style>
