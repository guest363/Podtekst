<script lang="ts">
import { onDestroy } from 'svelte'
import type { OkResponse, Person, VoiceDetail } from '../lib/api'
import { readJsonSafe } from '../lib/api'
import { claimAudio, releaseAudio } from '../lib/audio-bus.ts'
import { errText } from '../lib/guards.ts'
import {
  clearVoiceDetail,
  deleteVoiceSample,
  hasVoiceprint,
  loadPeople,
  loadVoiceDetail,
  peopleState,
  snippetUrl,
  voiceprintCount,
  voiceprintDuration,
} from '../lib/people.svelte.ts'
import {
  createPack,
  deletePack,
  exportPack,
  importPack,
  settings,
  statusBadge,
  togglePack,
} from '../lib/settings.svelte.ts'
import { toast, toastConfirm } from '../lib/toast.svelte.ts'
import Notice from './notice.svelte'

let subTab = $state<'list' | 'packs'>('list')
let packFileInput: HTMLInputElement | null = $state(null)

const personKey = (p: Person): string => `${p.pack_id || 'default'}:${p.name}`

let filtered = $derived(
  peopleState.list.filter((p) => {
    const q = peopleState.query.trim().toLowerCase()
    const matchQ =
      !q ||
      String(p.name || '')
        .toLowerCase()
        .includes(q) ||
      String(p.role || '')
        .toLowerCase()
        .includes(q)
    const matchPack =
      peopleState.selectedPackFilter === 'all' ||
      (p.pack_id || 'default') === peopleState.selectedPackFilter
    return matchQ && matchPack
  }),
)

let addingNew = $state(false)
let editingPerson = $state<Person | null>(null)
let name = $state('')
let role = $state('')
let targetPackId = $state('default')
let saving = $state(false)
let packDropdownOpen = $state(false)
let packDropdownUp = $state(false)
let selectedPackName = $derived(
  peopleState.packs.find((p) => p.id === targetPackId)?.name || 'Основной профиль',
)
let editingKey = $derived(editingPerson ? personKey(editingPerson) : '')
let totalVoiceSec = $derived(
  (peopleState.voiceDetail?.prototypes || []).reduce(
    (sum, proto) => sum + (typeof proto.duration_sec === 'number' ? proto.duration_sec : 0),
    0,
  ),
)

const pluralPeople = (n: number): string => {
  const mod10 = n % 10
  const mod100 = n % 100
  if (mod10 === 1 && mod100 !== 11) return 'участник'
  if (mod10 >= 2 && mod10 <= 4 && (mod100 < 10 || mod100 >= 20)) return 'участника'
  return 'участников'
}

let showPackGroups = $derived(
  peopleState.selectedPackFilter === 'all' && peopleState.packs.length > 1,
)

let packGroups = $derived.by(() => {
  if (!showPackGroups) {
    return [{ id: peopleState.selectedPackFilter, name: '', people: filtered }]
  }
  const byPack = new Map<string, Person[]>()
  for (const p of filtered) {
    const pid = p.pack_id || 'default'
    const list = byPack.get(pid)
    if (list) list.push(p)
    else byPack.set(pid, [p])
  }
  const groups: { id: string; name: string; people: Person[] }[] = []
  for (const pk of peopleState.packs) {
    const list = byPack.get(pk.id)
    if (list?.length) {
      groups.push({ id: pk.id, name: pk.name, people: list })
      byPack.delete(pk.id)
    }
  }
  for (const [id, list] of byPack) {
    groups.push({ id, name: list[0]?.pack_name || 'Основной профиль', people: list })
  }
  return groups
})

let consistencyMessage = $derived.by(() => {
  const consistency = peopleState.voiceDetail?.consistency
  if (consistency?.status !== 'mixed') return ''
  const protos = peopleState.voiceDetail?.prototypes || []
  const suspects = protos.map((pr, idx) => (pr.suspect ? idx + 1 : 0)).filter((n) => n > 0)
  if (suspects.length > 0) {
    const list = suspects.map((n) => `Голос ${n}`).join(', ')
    return suspects.length === 1
      ? `Выбивается ${list}: прослушайте и сравните с остальными.`
      : `Выбиваются ${list}: прослушайте и сравните с остальными.`
  }
  const pair = consistency.worst_pair
  if (
    Array.isArray(pair) &&
    pair.length === 2 &&
    pair[0] >= 0 &&
    pair[1] >= 0 &&
    pair[0] < protos.length &&
    pair[1] < protos.length
  ) {
    const pct =
      typeof consistency.min_similarity === 'number'
        ? `, сходство ${Math.max(0, Math.round(consistency.min_similarity * 100))}%`
        : ''
    return `Сильнее всего отличаются Голос ${pair[0] + 1} и Голос ${pair[1] + 1}${pct}. Прослушайте их и удалите лишний.`
  }
  return 'Образцы заметно отличаются друг от друга. Прослушайте их и удалите лишние.'
})

const togglePackDropdown = (e: MouseEvent): void => {
  if (packDropdownOpen) {
    packDropdownOpen = false
    return
  }
  const rect =
    e.currentTarget instanceof HTMLElement ? e.currentTarget.getBoundingClientRect() : null
  packDropdownUp = Boolean(
    rect && window.innerHeight - rect.bottom < 230 && rect.top > window.innerHeight - rect.bottom,
  )
  packDropdownOpen = true
}

const selectPack = (id: string): void => {
  targetPackId = id
  packDropdownOpen = false
}

const setSubTab = (tab: 'list' | 'packs'): void => {
  if (tab === 'packs') stopVoice()
  subTab = tab
}

$effect(() => {
  if (!packDropdownOpen) return
  const onScroll = (e: Event) => {
    const target = e.target instanceof HTMLElement ? e.target : null
    if (target?.closest?.('.pack-dropdown-popover')) return
    packDropdownOpen = false
  }
  window.addEventListener('scroll', onScroll, { capture: true, passive: true })
  return () => {
    window.removeEventListener('scroll', onScroll, { capture: true })
  }
})

const startAdd = (): void => {
  editingPerson = null
  addingNew = true
  name = ''
  role = ''
  targetPackId =
    peopleState.selectedPackFilter !== 'all'
      ? peopleState.selectedPackFilter
      : peopleState.packs[0]?.id || 'default'
  packDropdownOpen = false
  clearVoiceDetail()
}

const startEdit = (p: Person): void => {
  if (editingPerson && personKey(editingPerson) === personKey(p)) {
    closeForm()
    return
  }
  addingNew = false
  editingPerson = p
  name = p.name || ''
  role = p.role || ''
  targetPackId = p.pack_id || 'default'
  packDropdownOpen = false
  clearVoiceDetail()
  if (p.name && hasVoiceprint(p.name)) void loadVoiceDetail(p.name)
}

const closeForm = (): void => {
  addingNew = false
  editingPerson = null
  name = ''
  role = ''
  targetPackId = 'default'
  packDropdownOpen = false
  stopVoice()
  clearVoiceDetail()
}

const savePerson = async (): Promise<void> => {
  const cleanName = name.trim()
  if (saving || !cleanName) return
  const cleanRole = role.trim() || 'Участник'
  saving = true
  try {
    const oldPack = editingPerson?.pack_id || 'default'
    const r = await fetch(editingPerson ? '/api/people/update' : '/api/people/add', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(
        editingPerson
          ? {
              old_name: editingPerson.name,
              name: cleanName,
              role: cleanRole,
              from_pack_id: oldPack,
              pack_id: targetPackId,
              target_pack_id: targetPackId,
            }
          : { name: cleanName, role: cleanRole, pack_id: targetPackId },
      ),
    })
    const d = await readJsonSafe<OkResponse>(r)
    if (!d.ok) {
      toast(d.error || 'Не удалось сохранить участника', 'error')
      return
    }
    toast(editingPerson ? `Участник «${cleanName}» сохранён` : `Участник «${cleanName}» добавлен`)
    closeForm()
    await loadPeople()
  } catch (e) {
    toast(`Не удалось сохранить участника: ${errText(e)}`, 'error')
  } finally {
    saving = false
  }
}

let voiceAudio: HTMLAudioElement | null = $state(null)
let playingProto = $state('')
let playingPersonKey = $state('')
let quickPlayLoadingKey = $state('')
let playSeq = 0

const stopVoice = (): void => {
  playSeq += 1
  if (voiceAudio) {
    releaseAudio(voiceAudio)
    voiceAudio.onended = null
    voiceAudio.onerror = null
    voiceAudio.pause()
  }
  voiceAudio = null
  playingProto = ''
  playingPersonKey = ''
  quickPlayLoadingKey = ''
}

onDestroy(stopVoice)

const playVoice = (packId: string, protoId: string, ownerKey = ''): void => {
  if (playingProto === protoId && playingPersonKey === ownerKey) {
    stopVoice()
    return
  }
  stopVoice()
  const audio = new Audio(snippetUrl(packId, protoId))
  claimAudio(audio, () => {
    if (voiceAudio === audio) stopVoice()
  })
  voiceAudio = audio
  playingProto = protoId
  playingPersonKey = ownerKey
  let failed = false
  const fail = (): void => {
    if (failed || voiceAudio !== audio) return
    failed = true
    stopVoice()
    toast('Не удалось воспроизвести образец', 'error')
  }
  audio.onended = () => {
    if (voiceAudio === audio) stopVoice()
  }
  audio.onerror = fail
  void audio.play().catch((err: unknown) => {
    if (err instanceof DOMException && err.name === 'AbortError') return
    fail()
  })
}

const quickPlayPerson = async (p: Person): Promise<void> => {
  const key = personKey(p)
  if (playingPersonKey === key) {
    stopVoice()
    return
  }
  stopVoice()
  const seq = ++playSeq
  let detail: VoiceDetail | null =
    peopleState.voiceDetailName === p.name && peopleState.voiceDetail
      ? peopleState.voiceDetail
      : null
  if (!detail) {
    quickPlayLoadingKey = key
    try {
      const r = await fetch(`/api/voiceprints/detail?name=${encodeURIComponent(p.name)}`)
      const d = await readJsonSafe<VoiceDetail & OkResponse>(r)
      if (seq !== playSeq) return
      if (!d.ok) {
        toast(d.error || 'Не удалось загрузить образцы голоса', 'error')
        return
      }
      detail = d
    } catch (e) {
      if (seq !== playSeq) return
      toast(`Не удалось загрузить образцы голоса: ${errText(e)}`, 'error')
      return
    } finally {
      if (quickPlayLoadingKey === key) quickPlayLoadingKey = ''
    }
  }
  const playable = (detail.prototypes || []).find((pr) => pr.has_snippet && pr.id)
  if (!playable?.id) {
    toast('Аудиофрагмент образца недоступен', 'error')
    return
  }
  playVoice(detail.pack_id ?? '', String(playable.id), key)
}

const fmtVoiceDate = (iso: unknown): string => {
  if (typeof iso !== 'string' || !iso) return ''
  const t = Date.parse(iso)
  if (Number.isNaN(t)) return ''
  try {
    return new Date(t).toLocaleDateString('ru-RU', { day: 'numeric', month: 'short' })
  } catch {
    return ''
  }
}

const removePerson = async (personName: string, packId: string): Promise<void> => {
  const normPack = packId || 'default'
  const key = `${normPack}:${personName}`
  try {
    const r = await fetch('/api/people/remove', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ name: personName, pack_id: normPack }),
    })
    const d = await readJsonSafe<OkResponse>(r)
    if (!d.ok) {
      toast(d.error || 'Не удалось убрать участника', 'error')
      return
    }
    if (playingPersonKey === key) stopVoice()
    if (editingKey === key) closeForm()
    toast(`«${personName}» убран из участников`)
    await loadPeople()
  } catch (e) {
    toast(`Не удалось убрать участника: ${errText(e)}`, 'error')
  }
}
</script>

{#snippet personFields()}
  <div class="form-grid">
    <div class="input-row">
      <label for="personName">Имя</label>
      <input
        id="personName"
        type="text"
        class="input-field"
        placeholder="Например, Алексей Смирнов"
        autocomplete="off"
        bind:value={name}
        onkeydown={(e) => {
          if (e.key === 'Enter') void savePerson()
          if (e.key === 'Escape') closeForm()
        }}
      />
    </div>
    <div class="input-row">
      <label for="personRole">Организация, роль</label>
      <input
        id="personRole"
        type="text"
        class="input-field"
        placeholder="Например, клиент"
        autocomplete="off"
        bind:value={role}
        onkeydown={(e) => {
          if (e.key === 'Enter') void savePerson()
          if (e.key === 'Escape') closeForm()
        }}
      />
    </div>
    {#if peopleState.packs.length > 1}
      <div class="input-row">
        <span class="input-label" id="packLabel">Голосовой пакет</span>
        <div class="custom-select-wrap">
          <button
            type="button"
            class="input-field custom-select-trigger"
            aria-haspopup="listbox"
            aria-expanded={packDropdownOpen}
            aria-labelledby="packLabel"
            onclick={(e) => togglePackDropdown(e)}
            onkeydown={(e) => {
              if (e.key === 'Escape' && packDropdownOpen) {
                e.stopPropagation()
                packDropdownOpen = false
              }
            }}
          >
            <span class="custom-select-val">{selectedPackName}</span>
            <span class="custom-select-chevron {packDropdownOpen ? 'open' : ''}" aria-hidden="true">
              <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round">
                <polyline points="6 9 12 15 18 9"></polyline>
              </svg>
            </span>
          </button>

          {#if packDropdownOpen}
            <button
              type="button"
              class="speaker-popover-backdrop"
              style="z-index: 65;"
              aria-label="Закрыть список"
              onclick={() => (packDropdownOpen = false)}
              onwheel={(e) => e.preventDefault()}
            ></button>
            <div
              class="speaker-select-popover pack-dropdown-popover {packDropdownUp ? 'open-up' : ''}"
              role="listbox"
              aria-label="Выбор голосового пакета"
            >
              {#each peopleState.packs as pk (pk.id)}
                <button
                  type="button"
                  class="speaker-select-item"
                  style={targetPackId === pk.id ? 'background: var(--bg-inset); font-weight: 600;' : ''}
                  onclick={() => selectPack(pk.id)}
                >
                  <span class="speaker-select-item-left">
                    <span
                      class="speaker-select-item-dot"
                      style={`background: ${targetPackId === pk.id ? 'var(--accent-blue)' : '#94a3b8'}`}
                    ></span>
                    <span class="speaker-select-item-name">{pk.name}</span>
                  </span>
                  {#if typeof pk.people_count === 'number'}
                    <span class="speaker-select-item-sub">{pk.people_count} уч.{pk.id === 'default' ? ' · по умолчанию' : ''}</span>
                  {:else if pk.id === 'default'}
                    <span class="speaker-select-item-sub">по умолчанию</span>
                  {/if}
                </button>
              {/each}
            </div>
          {/if}
        </div>
      </div>
    {/if}
  </div>
{/snippet}

<div class="people-pane" aria-label="Участники встречи">
  <div class="people-head">
    <div class="people-head-left">
      <div class="card-title">
        Участники
        {#if peopleState.list.length > 0}
          <span class="count-badge">{peopleState.list.length}</span>
        {/if}
      </div>
      {#if peopleState.packs.length > 1}
        <div class="seg-bar people-seg" role="tablist" aria-label="Подразделы участников">
          <button
            type="button"
            class="seg-item {subTab === 'list' ? 'active' : ''}"
            role="tab"
            aria-selected={subTab === 'list'}
            onclick={() => setSubTab('list')}
          >
            Участники ({peopleState.list.length})
          </button>
          <button
            type="button"
            class="seg-item {subTab === 'packs' ? 'active' : ''}"
            role="tab"
            aria-selected={subTab === 'packs'}
            onclick={() => setSubTab('packs')}
          >
            Голосовые пакеты ({peopleState.packs.length})
          </button>
        </div>
      {/if}
    </div>
    <div class="header-actions">
      {#if subTab === 'list'}
        <input
          type="search"
          class="input-field people-search"
          placeholder="Найти участника…"
          autocomplete="off"
          aria-label="Найти участника"
          bind:value={peopleState.query}
        />
      {/if}
      {#if peopleState.packs.length <= 1}
        <button
          type="button"
          class="btn-secondary"
          onclick={() => setSubTab(subTab === 'list' ? 'packs' : 'list')}
        >
          {subTab === 'list' ? 'Пакеты' : '← К участникам'}
        </button>
      {/if}
      {#if subTab === 'list' && !addingNew}
        <button type="button" class="btn-secondary" onclick={startAdd}>
          + Добавить участника
        </button>
      {/if}
    </div>
  </div>

  {#if subTab === 'list'}
    {#if addingNew}
      <div class="inline-person-form">
        <div class="form-top">
          <span class="form-title">Новый участник</span>
          <button type="button" class="icon-btn btn-sm" aria-label="Закрыть форму" onclick={closeForm}>✕</button>
        </div>
        {@render personFields()}
        <div class="row-end form-actions">
          <button type="button" class="btn-secondary btn-sm" onclick={closeForm}>Отмена</button>
          <button
            type="button"
            class="btn-primary btn-sm"
            disabled={saving || !name.trim()}
            onclick={() => void savePerson()}
          >
            Добавить
          </button>
        </div>
      </div>
    {/if}

    {#if peopleState.packs.length > 1}
      <div class="pack-filter-bar" role="tablist" aria-label="Фильтр по голосовым пакетам">
        <button
          type="button"
          class="rec-cal-btn {peopleState.selectedPackFilter === 'all' ? 'active' : ''}"
          onclick={() => (peopleState.selectedPackFilter = 'all')}
        >
          Все ({peopleState.list.length})
        </button>
        {#each peopleState.packs as pk (pk.id)}
          {const count = $derived(peopleState.list.filter((p) => (p.pack_id || 'default') === pk.id).length)}
          <button
            type="button"
            class="rec-cal-btn {peopleState.selectedPackFilter === pk.id ? 'active' : ''}"
            onclick={() => (peopleState.selectedPackFilter = pk.id)}
          >
            {pk.name} ({count})
          </button>
        {/each}
      </div>
    {/if}

    <div class="help-text">
      Голос привязывается кнопкой «Запомнить» на странице расшифровки; нажмите на участника, чтобы прослушать или очистить образцы.
    </div>

    {#if peopleState.error}
      <div class="empty-note" role="status">
        Не удалось обновить список участников: {peopleState.error}
      </div>
    {:else if filtered.length === 0}
      <div class="empty-note">
        <span class="empty-icon" aria-hidden="true">
          <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
            <circle cx="12" cy="7" r="4" />
            <path d="M5.5 21a6.5 6.5 0 0 1 13 0" />
          </svg>
        </span>
        <span class="empty-title">
          {peopleState.list.length ? 'Ничего не найдено' : 'Участников пока нет'}
        </span>
        {#if !peopleState.list.length}
          <span class="empty-sub">Добавьте первого участника кнопкой выше.</span>
        {/if}
      </div>
    {:else}
      <div class="people-list">
        {#each packGroups as group (group.id)}
          <div class={showPackGroups ? 'rec-group' : 'people-group-flat'}>
            {#if showPackGroups}
              <div class="rec-sticky-header">
                <div class="rec-sticky-left">
                  <span class="rec-sticky-title">{group.name}</span>
                </div>
                <span class="rec-sticky-count">
                  {group.people.length} {pluralPeople(group.people.length)}
                </span>
              </div>
            {/if}
            {#each group.people as p (personKey(p))}
              {const key = $derived(personKey(p))}
              {const isExpanded = $derived(editingKey === key)}
              {const hasVoice = $derived(hasVoiceprint(p.name))}
              {const count = $derived(voiceprintCount(p.name) || 0)}
              {const detailMatches = $derived(isExpanded && peopleState.voiceDetailName === p.name)}
              {const durSec = $derived(detailMatches && totalVoiceSec > 0 ? totalVoiceSec : voiceprintDuration(p.name))}
              {const isMixed = $derived(detailMatches && peopleState.voiceDetail?.consistency?.status === 'mixed')}
              {const isRowPlaying = $derived(playingPersonKey === key)}
              {const isRowLoading = $derived(quickPlayLoadingKey === key)}
              <div class="people-entry {isExpanded ? 'expanded' : ''}">
                <div class="rec-item rec-card people-row {isExpanded ? 'expanded' : ''}">
                  <button
                    type="button"
                    class="rec-row-hit"
                    aria-expanded={isExpanded}
                    aria-label={`${isExpanded ? 'Свернуть' : 'Открыть'} участника ${p.name}`}
                    onclick={() => startEdit(p)}
                  ></button>
                  <div class="rec-info">
                    <span class="rec-name-row">
                      <span class="rec-name">{p.name}</span>
                      {#if hasVoice}
                        <span class="voice-badge {isMixed ? 'warn' : ''}">
                          {count || 1} обр.{durSec > 0 ? ` · ${durSec.toFixed(1)} с` : ''}
                        </span>
                      {/if}
                    </span>
                    <span class="rec-meta">
                      {p.role || (p.is_external ? 'Гость' : 'Участник')}{#if !hasVoice} • Нет голоса{:else if isMixed} • <span class="rec-state-queued">Расхождение</span>{/if}
                    </span>
                  </div>
                  <div class="rec-row-anchor" aria-hidden="true">
                    {#if isRowPlaying}
                      <span class="rec-playing-pill">Играет</span>
                    {/if}
                    <svg
                      class="people-chevron {isExpanded ? 'open' : ''}"
                      width="14"
                      height="14"
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      stroke-width="1.8"
                      stroke-linecap="round"
                      stroke-linejoin="round"
                    >
                      <polyline points="9 18 15 12 9 6" />
                    </svg>
                  </div>
                  <div class="rec-actions rec-actions-overlay">
                    {#if hasVoice}
                      <button
                        type="button"
                        class="slim-play {isRowPlaying ? 'playing' : ''}"
                        disabled={isRowLoading}
                        title={isRowPlaying ? 'Остановить' : 'Слушать голос'}
                        aria-label={isRowPlaying ? `Остановить голос ${p.name}` : `Слушать голос ${p.name}`}
                        onclick={() => void quickPlayPerson(p)}
                      >
                        {#if isRowPlaying}
                          <svg width="10" height="10" viewBox="0 0 12 12" aria-hidden="true">
                            <rect x="2" y="2" width="8" height="8" rx="1" fill="currentColor" />
                          </svg>
                        {:else}
                          <svg class="play-glyph" width="12" height="12" viewBox="0 0 12 12" aria-hidden="true">
                            <path d="M3.6 2.1v7.8L10.2 6z" fill="currentColor" />
                          </svg>
                        {/if}
                      </button>
                    {/if}
                    <button
                      type="button"
                      class="rec-delete-icon"
                      title="Убрать из участников"
                      aria-label={`Убрать участника ${p.name}`}
                      onclick={() =>
                        toastConfirm(
                          `Убрать «${p.name}» из пакета «${p.pack_name || 'Основной профиль'}»?`,
                          'Убрать',
                          () => void removePerson(p.name, p.pack_id || 'default'),
                        )}
                    >
                      <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                        <path d="M4 7h16M9 7V4h6v3M7 7l1 13h8l1-13M10 11v6M14 11v6" />
                      </svg>
                    </button>
                  </div>
                </div>

                {#if isExpanded}
                  <div class="row-detail-panel">
                    {@render personFields()}

                    {#if editingPerson && editingPerson.name && peopleState.voiceDetailName === editingPerson.name}
                      <div class="voice-list">
                        <div class="voice-list-header">
                          <span class="voice-list-title">
                            Голоса в базе: {peopleState.voiceDetail?.prototypes?.length || 0}{totalVoiceSec > 0 ? ` · ${totalVoiceSec.toFixed(1)} с` : ''}
                          </span>
                        </div>
                        {#if consistencyMessage}
                          <Notice tone="warn">{consistencyMessage}</Notice>
                        {/if}
                        {#if !peopleState.voiceDetail}
                          <div class="empty-note">Загружаю образцы…</div>
                        {:else if !(peopleState.voiceDetail.prototypes?.length || 0)}
                          <div class="empty-note">Образцов нет. Голос запоминается из расшифровки кнопкой «Запомнить».</div>
                        {:else}
                          <div class="voice-grid">
                            {#each peopleState.voiceDetail.prototypes || [] as proto, i (proto.id || i)}
                              {const pid = $derived(String(proto.id || ''))}
                              {const isSamplePlaying = $derived(playingProto === pid)}
                              {const targetName = $derived(p.name)}
                              {const targetPack = $derived(peopleState.voiceDetail?.pack_id)}
                              {const showSim = $derived(isMixed && typeof proto.similarity === 'number')}
                              {const subMeta = $derived([fmtVoiceDate(proto.created_at), !proto.has_snippet ? 'без аудио' : ''].filter(Boolean).join(' · '))}
                              <div class="voice-card {proto.suspect ? 'suspect' : ''} {isSamplePlaying ? 'playing' : ''}">
                                <div class="voice-card-left">
                                  {#if proto.has_snippet && pid}
                                    <button
                                      type="button"
                                      class="voice-btn play {isSamplePlaying ? 'playing' : ''}"
                                      title={isSamplePlaying ? 'Остановить образец' : 'Прослушать образец'}
                                      aria-label={`Прослушать голос ${i + 1}`}
                                      onclick={() => playVoice(peopleState.voiceDetail?.pack_id ?? '', pid, key)}
                                    >
                                      {#if isSamplePlaying}
                                        <svg width="8" height="8" viewBox="0 0 12 12" aria-hidden="true">
                                          <rect x="2" y="2" width="8" height="8" rx="1" fill="currentColor" />
                                        </svg>
                                      {:else}
                                        <svg width="9" height="9" viewBox="0 0 12 12" aria-hidden="true">
                                          <path d="M3.6 2.1v7.8L10.2 6z" fill="currentColor" />
                                        </svg>
                                      {/if}
                                    </button>
                                  {/if}
                                  <div class="voice-card-meta">
                                    <span class="voice-name">
                                      Голос {i + 1}{typeof proto.duration_sec === 'number' ? ` · ${proto.duration_sec.toFixed(1)} с` : ''}{showSim ? ` · ${Math.max(0, Math.round((proto.similarity ?? 0) * 100))}%` : ''}{#if proto.suspect}<span class="voice-flag">непохож</span>{/if}
                                    </span>
                                    {#if subMeta}
                                      <span class="voice-date">{subMeta}</span>
                                    {/if}
                                  </div>
                                </div>
                                <button
                                  type="button"
                                  class="rec-delete-icon"
                                  title="Удалить этот образец"
                                  aria-label={`Удалить голос ${i + 1}`}
                                  onclick={() =>
                                    toastConfirm(
                                      `Удалить образец «Голос ${i + 1}» у «${targetName}»? Остальные голоса сохранятся.`,
                                      'Удалить',
                                      () => {
                                        if (playingProto === pid) stopVoice()
                                        void deleteVoiceSample(targetName, pid, targetPack)
                                      },
                                    )}
                                >
                                  <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                                    <path d="M4 7h16M9 7V4h6v3M7 7l1 13h8l1-13M10 11v6M14 11v6" />
                                  </svg>
                                </button>
                              </div>
                            {/each}
                          </div>
                        {/if}
                      </div>
                    {/if}

                    <div class="row-end form-actions">
                      <button type="button" class="btn-secondary btn-sm" onclick={closeForm}>Отмена</button>
                      <button
                        type="button"
                        class="btn-primary btn-sm"
                        disabled={saving || !name.trim()}
                        onclick={() => void savePerson()}
                      >
                        Сохранить
                      </button>
                    </div>
                  </div>
                {/if}
              </div>
            {/each}
          </div>
        {/each}
      </div>
    {/if}
  {:else}
    <div class="packs-pane" role="tabpanel" aria-label="Голосовые пакеты">
      <div class="help-text">
        Наборы голосов и участников: личные, рабочие или проектные. Выключенный пакет не участвует
        в распознавании. Экспорт сохраняет пакет в папку записей, импорт принимает файлы .voicepack.zip и .json.
      </div>
      <div class="row-start">
        <input
          type="text"
          class="input-field"
          placeholder="Название нового пакета"
          autocomplete="off"
          aria-label="Название нового пакета"
          bind:value={settings.newPackName}
          onkeydown={(e) => {
            if (e.key === 'Enter') void createPack()
          }}
        />
        <button class="btn-secondary" onclick={() => void createPack()}>Создать пакет</button>
        <button class="btn-secondary" onclick={() => packFileInput?.click()}>Импортировать</button>
        <input
          type="file"
          accept=".zip,.json"
          hidden
          aria-label="Выбрать файл пакета для импорта"
          bind:this={packFileInput}
          onchange={(e) => {
            const f = e.currentTarget.files?.[0]
            e.currentTarget.value = ''
            if (f) void importPack(f)
          }}
        />
      </div>
      <div class="recordings-list" id="packsListSettings">
        {#if peopleState.packs.length === 0}
          <div class="empty-note">Пакетов пока нет. Создайте первый кнопкой выше.</div>
        {:else}
          {#each peopleState.packs as p (p.id)}
            <div class="rec-item">
              <div class="rec-info">
                <span class="rec-name">{p.name}</span>
                <span class="rec-meta">
                  Голосов: {p.voiceprints_count || 0} •
                  <button
                    type="button"
                    class="link-meta-btn"
                    title="Показать участников этого пакета"
                    onclick={() => {
                      peopleState.selectedPackFilter = p.id
                      setSubTab('list')
                    }}
                  >
                    Участников: {p.people_count || 0} →
                  </button>
                </span>
              </div>
              <div class="rec-actions">
                {@html statusBadge(p.enabled ? 'ok' : '', p.enabled ? 'Вкл' : 'Выкл')}
                <button class="btn-secondary btn-sm" onclick={() => void togglePack(p)}>
                  {p.enabled ? 'Выключить' : 'Включить'}
                </button>
                <button class="btn-secondary btn-sm" onclick={() => void exportPack(p)}>
                  Экспорт
                </button>
                {#if p.id !== 'default'}
                  <button class="btn-secondary btn-sm" onclick={() => deletePack(p)}>
                    Удалить
                  </button>
                {/if}
              </div>
            </div>
          {/each}
        {/if}
      </div>
    </div>
  {/if}
</div>

<style>
  .people-pane {
    display: flex;
    flex-direction: column;
    gap: 12px;
    width: 100%;
    min-width: 0;
  }
  .people-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px 14px;
    flex-wrap: wrap;
  }
  .people-head-left {
    display: flex;
    align-items: center;
    gap: 12px;
    flex-wrap: wrap;
  }
  .people-seg .seg-item {
    flex: 0 0 auto;
    padding: 5px 12px;
    white-space: nowrap;
  }
  .packs-pane {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .link-meta-btn {
    border: none;
    background: transparent;
    padding: 0;
    font: inherit;
    font-size: 11.5px;
    font-weight: 600;
    color: var(--accent-blue);
    cursor: pointer;
    text-decoration: underline;
    text-underline-offset: 2px;
  }
  .link-meta-btn:hover {
    color: #1a4299;
  }
  .people-search {
    width: 170px;
    padding: 6px 10px;
    font-size: 12px;
  }
  .pack-filter-bar {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    align-items: center;
  }
  .people-list {
    display: flex;
    flex-direction: column;
  }
  .people-group-flat {
    display: flex;
    flex-direction: column;
  }
  .people-list .rec-sticky-header + .people-entry {
    border-top: none;
  }
  @media (min-width: 641px) {
    .people-list .rec-sticky-header {
      top: -18px;
    }
  }
  .voice-badge {
    background: var(--accent-ok-bg);
    color: var(--accent-ok);
    font-size: 11px;
    font-weight: 600;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
    padding: 1px 7px;
    border-radius: var(--radius-pill);
    flex-shrink: 0;
  }
  .voice-badge.warn {
    background: var(--accent-amber-bg);
    color: var(--accent-amber);
  }
  .people-entry {
    border-top: 1px solid var(--border-soft);
  }
  .people-entry:first-child {
    border-top: none;
  }
  .people-row.rec-card {
    grid-template-columns: minmax(0, 1fr) auto;
    border-top: none;
  }
  .people-row.expanded {
    background: var(--bg-inset);
  }
  .people-row button:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: 2px;
  }
  .people-row:not(:hover):has(.rec-row-hit:focus:not(:focus-visible)) .rec-actions-overlay {
    opacity: 0;
    pointer-events: none;
  }
  .people-row:not(:hover):has(.rec-row-hit:focus:not(:focus-visible)) .rec-row-anchor {
    opacity: 1;
  }
  .people-row .slim-play {
    border-color: transparent;
    box-shadow: none;
  }
  .people-row .slim-play.playing {
    background: var(--accent-blue);
    color: #fff;
  }
  .people-row .slim-play.playing svg {
    color: #fff;
  }
  .people-row .slim-play:disabled {
    opacity: 0.55;
    cursor: wait;
    transform: none;
  }
  .people-chevron {
    transition: transform 160ms var(--ease-spring);
  }
  .people-chevron.open {
    transform: rotate(90deg);
  }
  .row-detail-panel {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 12px 10px 14px;
  }
  .form-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(200px, 1fr));
    gap: 10px;
  }
  .custom-select-wrap {
    position: relative;
    width: 100%;
  }
  .custom-select-trigger {
    display: flex;
    align-items: center;
    justify-content: space-between;
    text-align: left;
    cursor: pointer;
    box-sizing: border-box;
  }
  .custom-select-val {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .custom-select-chevron {
    display: inline-flex;
    align-items: center;
    color: var(--text-faint);
    transition: transform 160ms var(--ease-spring);
    flex-shrink: 0;
    margin-left: 8px;
  }
  .custom-select-chevron.open {
    transform: rotate(180deg);
  }
  .pack-dropdown-popover {
    position: absolute;
    top: calc(100% + 4px);
    left: 0;
    right: 0;
    width: 100%;
    min-width: 0;
    max-width: 100%;
    max-height: 220px;
    z-index: 70;
    box-sizing: border-box;
  }
  .pack-dropdown-popover.open-up {
    top: auto;
    bottom: calc(100% + 4px);
  }
  .inline-person-form {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 12px 10px;
    border-top: 1px solid var(--border-soft);
    border-bottom: 1px solid var(--border-soft);
    animation: fadeIn 180ms var(--ease-spring);
  }
  .form-top {
    display: flex;
    justify-content: space-between;
    align-items: center;
  }
  .form-top .icon-btn {
    width: 24px;
    height: 24px;
    font-size: 12px;
    border: none;
    background: transparent;
    color: var(--text-faint);
  }
  .form-top .icon-btn:hover {
    background: rgba(15, 30, 51, 0.06);
    color: var(--text-primary);
  }
  .form-title {
    font-size: 13.5px;
    font-weight: 800;
    color: var(--text-primary);
  }
  .form-actions {
    gap: 8px;
    margin-top: 2px;
  }
  .voice-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 10px 0 0;
    border-top: 1px solid var(--border-soft);
  }
  .voice-list-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .voice-list-title {
    font-size: 12.5px;
    font-weight: 800;
    color: var(--text-primary);
    font-variant-numeric: tabular-nums;
  }
  .voice-grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
    gap: 8px;
  }
  .voice-card {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 6px 8px;
    border: none;
    border-radius: var(--radius-inner);
    background: transparent;
    transition: background 140ms ease;
  }
  .voice-card:hover {
    background: var(--bg-inset);
  }
  .voice-card.playing {
    background: var(--accent-blue-soft);
  }
  .voice-card.suspect {
    background: var(--accent-amber-bg);
  }
  .voice-card-left {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .voice-card-meta {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .voice-name {
    font-size: 12px;
    font-weight: 600;
    color: var(--text-primary);
    font-variant-numeric: tabular-nums;
  }
  .voice-card.suspect .voice-name {
    color: var(--accent-amber);
  }
  .voice-date {
    font-size: 11px;
    color: var(--text-faint);
  }
  .voice-flag {
    margin-left: 6px;
    font-size: 10.5px;
    font-weight: 600;
    color: var(--accent-amber);
  }
  .voice-btn {
    width: 24px;
    height: 24px;
    border-radius: 50%;
    flex-shrink: 0;
    border: none;
    background: transparent;
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 0;
    transition: transform 160ms var(--ease-spring), background 160ms var(--ease-spring), color 160ms var(--ease-spring);
  }
  .voice-btn.play {
    background: var(--accent-blue-soft);
    color: var(--accent-blue);
  }
  .voice-btn.play:hover {
    background: var(--accent-blue-soft-hover);
    transform: scale(1.08);
  }
  .voice-btn.play:active {
    transform: scale(0.95);
  }
  .voice-btn.play.playing {
    background: var(--accent-blue);
    color: #fff;
  }
  @media (max-width: 640px) {
    .people-head .header-actions {
      width: 100%;
      flex-wrap: wrap;
    }
    .people-search {
      flex: 1 1 140px;
      width: auto;
    }
  }
  @media (max-width: 640px), (hover: none) {
    .people-row .rec-row-anchor {
      display: none;
    }
    .people-row .rec-actions.rec-actions-overlay {
      position: static;
      opacity: 1;
      pointer-events: auto;
      background: none;
      padding: 0;
      grid-column: auto;
    }
  }
</style>
