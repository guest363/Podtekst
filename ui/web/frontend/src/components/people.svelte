<script lang="ts">
import { onDestroy } from 'svelte'
import type { OkResponse, Person, VoiceDetail } from '../lib/api'
import { readJsonSafe } from '../lib/api'
import { errText } from '../lib/guards.ts'
import {
  deleteVoice,
  deleteVoiceSample,
  hasVoiceprint,
  loadPeople,
  loadVoiceDetail,
  peopleState,
  snippetUrl,
  voiceprintCount,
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

const togglePackDropdown = (): void => {
  packDropdownOpen = !packDropdownOpen
}

const selectPack = (id: string): void => {
  targetPackId = id
  packDropdownOpen = false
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
  peopleState.voiceDetail = null
  peopleState.voiceDetailName = ''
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
  peopleState.voiceDetail = null
  peopleState.voiceDetailName = ''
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
  peopleState.voiceDetail = null
  peopleState.voiceDetailName = ''
}

const savePerson = async (): Promise<void> => {
  const cleanName = name.trim()
  if (!cleanName) return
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

const stopVoice = (): void => {
  voiceAudio?.pause()
  voiceAudio = null
  playingProto = ''
  playingPersonKey = ''
}

onDestroy(stopVoice)

const playVoice = (packId: string, protoId: string, ownerKey = ''): void => {
  if (playingProto === protoId) {
    stopVoice()
    return
  }
  stopVoice()
  const audio = new Audio(snippetUrl(packId, protoId))
  voiceAudio = audio
  playingProto = protoId
  playingPersonKey = ownerKey
  audio.onended = () => {
    if (playingProto === protoId) stopVoice()
  }
  audio.onerror = () => {
    if (playingProto === protoId) stopVoice()
    toast('Не удалось воспроизвести образец', 'error')
  }
  void audio.play().catch(() => {
    stopVoice()
    toast('Не удалось воспроизвести образец', 'error')
  })
}

const quickPlayPerson = async (p: Person): Promise<void> => {
  const key = personKey(p)
  if (playingPersonKey === key) {
    stopVoice()
    return
  }
  if (peopleState.voiceDetailName === p.name && peopleState.voiceDetail) {
    const playable = peopleState.voiceDetail.prototypes?.find((pr) => pr.has_snippet && pr.id)
    if (playable?.id) {
      playVoice(
        String(peopleState.voiceDetail.pack_id || p.pack_id || ''),
        String(playable.id),
        key,
      )
      return
    }
    toast('Аудиофрагмент образца недоступен', 'error')
    return
  }
  quickPlayLoadingKey = key
  try {
    const r = await fetch(`/api/voiceprints/detail?name=${encodeURIComponent(p.name)}`)
    const d = await readJsonSafe<VoiceDetail & OkResponse>(r)
    if (!d.ok) {
      toast(d.error || 'Не удалось загрузить образцы голоса', 'error')
      return
    }
    const playable = (d.prototypes || []).find((pr) => pr.has_snippet && pr.id)
    if (!playable?.id) {
      toast('Аудиофрагмент образца недоступен', 'error')
      return
    }
    playVoice(String(d.pack_id || p.pack_id || ''), String(playable.id), key)
  } catch (e) {
    toast(`Не удалось загрузить образцы голоса: ${errText(e)}`, 'error')
  } finally {
    if (quickPlayLoadingKey === key) quickPlayLoadingKey = ''
  }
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
  try {
    const r = await fetch('/api/people/remove', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ name: personName, pack_id: packId || 'default' }),
    })
    const d = await readJsonSafe<OkResponse>(r)
    if (!d.ok) {
      toast(d.error || 'Не удалось убрать участника', 'error')
      return
    }
    if (editingPerson?.name === personName && (editingPerson?.pack_id || 'default') === packId) {
      closeForm()
    }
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
            onclick={togglePackDropdown}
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
              class="speaker-select-popover pack-dropdown-popover"
              role="listbox"
              aria-label="Выбор голосового пакета"
            >
              {#each peopleState.packs as pk (pk.id)}
                <button
                  type="button"
                  class="speaker-select-item"
                  style={targetPackId === pk.id ? 'background: #f1f5f9; font-weight: 600;' : ''}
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
            onclick={() => (subTab = 'list')}
          >
            Участники ({peopleState.list.length})
          </button>
          <button
            type="button"
            class="seg-item {subTab === 'packs' ? 'active' : ''}"
            role="tab"
            aria-selected={subTab === 'packs'}
            onclick={() => (subTab = 'packs')}
          >
            Голосовые пакеты ({peopleState.packs.length})
          </button>
        </div>
      {/if}
    </div>
    <div class="row-start">
      {#if peopleState.packs.length <= 1}
        <button
          type="button"
          class="btn-secondary"
          onclick={() => (subTab = subTab === 'list' ? 'packs' : 'list')}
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

    <div class="people-toolbar">
      {#if peopleState.packs.length > 1}
        <div class="pack-filter-bar" role="tablist" aria-label="Фильтр по голосовым пакетам">
          <button
            type="button"
            class="pack-filter-btn {peopleState.selectedPackFilter === 'all' ? 'active' : ''}"
            onclick={() => (peopleState.selectedPackFilter = 'all')}
          >
            Все ({peopleState.list.length})
          </button>
          {#each peopleState.packs as pk (pk.id)}
            {@const count = peopleState.list.filter((p) => (p.pack_id || 'default') === pk.id).length}
            <button
              type="button"
              class="pack-filter-btn {peopleState.selectedPackFilter === pk.id ? 'active' : ''}"
              onclick={() => (peopleState.selectedPackFilter = pk.id)}
            >
              {pk.name} ({count})
            </button>
          {/each}
        </div>
      {/if}

      <input
        type="search"
        class="input-field people-search"
        placeholder="Найти участника…"
        autocomplete="off"
        aria-label="Найти участника"
        bind:value={peopleState.query}
      />
    </div>

    <div class="help-text">
      Голос привязывается кнопкой «Запомнить» на странице расшифровки; раскройте строку, чтобы прослушать или очистить образцы.
    </div>

    {#if peopleState.error}
      <div class="empty-note" role="status">
        Не удалось обновить список участников: {peopleState.error}
      </div>
    {:else if filtered.length === 0}
      <div class="empty-note">
        {peopleState.list.length ? 'Ничего не найдено' : 'Участников пока нет. Добавьте первого кнопкой выше.'}
      </div>
    {:else}
      <div class="people-table-wrap">
        <table class="people-table">
          <thead>
            <tr>
              <th>Участник</th>
              {#if peopleState.packs.length > 1}
                <th class="col-pack">Пакет</th>
              {/if}
              <th>Образцы</th>
              <th class="col-status">Статус</th>
              <th class="col-actions">Действия</th>
            </tr>
          </thead>
          <tbody>
            {#each filtered as p (personKey(p))}
              {@const key = personKey(p)}
              {@const isExpanded = editingKey === key}
              {@const hasVoice = hasVoiceprint(p.name)}
              {@const count = voiceprintCount(p.name) || 0}
              {@const isMixed =
                isExpanded &&
                peopleState.voiceDetailName === p.name &&
                peopleState.voiceDetail?.consistency?.status === 'mixed'}
              {@const isRowPlaying = playingPersonKey === key}
              {@const isRowLoading = quickPlayLoadingKey === key}
              <tr class="people-row {isExpanded ? 'expanded' : ''}">
                <td class="cell-person">
                  <button
                    type="button"
                    class="row-expand-trigger"
                    aria-expanded={isExpanded}
                    onclick={() => startEdit(p)}
                  >
                    <span class="person-name">{p.name}</span>
                    <span class="person-role">
                      {p.role || (p.is_external ? 'Гость' : 'Участник')}
                    </span>
                  </button>
                </td>
                {#if peopleState.packs.length > 1}
                  <td class="cell-pack">{p.pack_name || 'Основной профиль'}</td>
                {/if}
                <td class="cell-samples">
                  {#if hasVoice}
                    <span class="samples-pill">
                      {count || 1} обр.{isExpanded && totalVoiceSec > 0 ? ` · ${totalVoiceSec.toFixed(1)} с` : ''}
                    </span>
                  {:else}
                    <span class="samples-empty">—</span>
                  {/if}
                </td>
                <td class="cell-status">
                  {#if !hasVoice}
                    <span class="status-badge">Нет голоса</span>
                  {:else if isMixed}
                    <span class="status-badge warn">Расхождение</span>
                  {:else}
                    <span class="status-badge ok">В базе</span>
                  {/if}
                </td>
                <td class="cell-actions">
                  <div class="row-actions">
                    {#if hasVoice}
                      <button
                        type="button"
                        class="btn-secondary btn-xs row-play-btn {isRowPlaying ? 'playing' : ''}"
                        disabled={isRowLoading}
                        aria-label={isRowPlaying ? `Остановить голос ${p.name}` : `Слушать голос ${p.name}`}
                        onclick={() => void quickPlayPerson(p)}
                      >
                        {#if isRowPlaying}
                          <svg width="8" height="8" viewBox="0 0 12 12" aria-hidden="true">
                            <rect x="2" y="2" width="8" height="8" rx="1" fill="currentColor" />
                          </svg>
                          Стоп
                        {:else}
                          <svg width="8" height="8" viewBox="0 0 12 12" aria-hidden="true">
                            <path d="M3.2 2v8L10.2 6z" fill="currentColor" />
                          </svg>
                          {isRowLoading ? '…' : 'Слушать'}
                        {/if}
                      </button>
                    {/if}
                    <button
                      type="button"
                      class="btn-secondary btn-xs"
                      aria-expanded={isExpanded}
                      aria-label={`${isExpanded ? 'Свернуть' : 'Изменить'} участника ${p.name}`}
                      onclick={() => startEdit(p)}
                    >
                      {isExpanded ? 'Свернуть' : hasVoice ? 'Образцы' : 'Изменить'}
                    </button>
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
                      <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                        <line x1="18" y1="6" x2="6" y2="18"></line>
                        <line x1="6" y1="6" x2="18" y2="18"></line>
                      </svg>
                    </button>
                  </div>
                </td>
              </tr>

              {#if isExpanded}
                <tr class="people-detail-row">
                  <td colspan={peopleState.packs.length > 1 ? 5 : 4}>
                    <div class="row-detail-panel">
                      {@render personFields()}

                      {#if editingPerson && editingPerson.name && peopleState.voiceDetailName === editingPerson.name}
                        <div class="voice-list">
                          <div class="voice-list-header">
                            <span class="voice-list-title">
                              Голоса в базе: {peopleState.voiceDetail?.prototypes?.length || 0}{totalVoiceSec > 0 ? ` · ${totalVoiceSec.toFixed(1)} с` : ''}
                            </span>
                            {#if (peopleState.voiceDetail?.prototypes?.length || 0) > 0}
                              <button
                                type="button"
                                class="link-danger"
                                onclick={() =>
                                  toastConfirm(
                                    `Удалить все образцы голоса у «${editingPerson?.name}»? Участник останется в списке.`,
                                    'Удалить',
                                    () => void deleteVoice(String(editingPerson?.name || '')),
                                  )}
                              >
                                Удалить голос
                              </button>
                            {/if}
                          </div>
                          {#if peopleState.voiceDetail?.consistency?.status === 'mixed'}
                            <div class="voice-consistency" role="status">
                              <span class="voice-consistency-dot" aria-hidden="true"></span>
                              <span>Образцы расходятся — проверьте, что все голоса принадлежат одному человеку.</span>
                            </div>
                          {/if}
                          {#if !peopleState.voiceDetail}
                            <div class="empty-note">Загружаю образцы…</div>
                          {:else if !(peopleState.voiceDetail.prototypes?.length || 0)}
                            <div class="empty-note">Образцов нет — голос запоминается из расшифровки кнопкой «Запомнить».</div>
                          {:else}
                            <div class="voice-grid">
                              {#each peopleState.voiceDetail.prototypes || [] as proto, i (proto.id || i)}
                                {@const pid = String(proto.id || '')}
                                {@const isSamplePlaying = playingProto === pid}
                                <div class="voice-card {proto.suspect ? 'suspect' : ''} {isSamplePlaying ? 'playing' : ''}">
                                  <div class="voice-card-left">
                                    {#if proto.has_snippet && pid}
                                      <button
                                        type="button"
                                        class="voice-btn play {isSamplePlaying ? 'playing' : ''}"
                                        title={isSamplePlaying ? 'Остановить образец' : 'Прослушать образец'}
                                        aria-label={`Прослушать голос ${i + 1}`}
                                        onclick={() => playVoice(String(peopleState.voiceDetail?.pack_id || ''), pid, key)}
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
                                        Голос {i + 1}{typeof proto.duration_sec === 'number' ? ` · ${proto.duration_sec.toFixed(1)} с` : ''}{#if proto.suspect}<span class="voice-flag">непохож</span>{/if}
                                      </span>
                                      {#if fmtVoiceDate(proto.created_at)}
                                        <span class="voice-date">{fmtVoiceDate(proto.created_at)}</span>
                                      {/if}
                                    </div>
                                  </div>
                                  <button
                                    type="button"
                                    class="voice-btn del"
                                    title="Удалить этот образец"
                                    aria-label={`Удалить голос ${i + 1}`}
                                    onclick={() =>
                                      toastConfirm(
                                        `Удалить образец «Голос ${i + 1}» у «${editingPerson?.name}»? Остальные голоса сохранятся.`,
                                        'Удалить',
                                        () => void deleteVoiceSample(String(editingPerson?.name || ''), pid, peopleState.voiceDetail?.pack_id),
                                      )}
                                  >
                                    <svg width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                                      <line x1="18" y1="6" x2="6" y2="18"></line>
                                      <line x1="6" y1="6" x2="18" y2="18"></line>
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
                  </td>
                </tr>
              {/if}
            {/each}
          </tbody>
        </table>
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
                      subTab = 'list'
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
  .people-toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
  }
  .people-search {
    width: 240px;
    max-width: 100%;
    flex: 0 1 240px;
    padding: 6px 11px;
    font-size: 12.5px;
  }
  .pack-filter-bar {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    align-items: center;
  }
  .pack-filter-btn {
    border: 1px solid var(--border-card);
    background: var(--bg-card);
    color: var(--text-muted);
    padding: 4px 10px;
    border-radius: var(--radius-pill);
    font-size: 11.5px;
    font-weight: 600;
    cursor: pointer;
    transition: all 140ms ease;
  }
  .pack-filter-btn:hover {
    color: var(--text-primary);
    background: var(--bg-inset);
  }
  .pack-filter-btn.active {
    background: #16233a;
    color: #fff;
    border-color: #16233a;
  }
  .people-table-wrap {
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    background: var(--bg-card);
  }
  .people-table {
    width: 100%;
    border-collapse: collapse;
    text-align: left;
  }
  .people-table thead th {
    background: var(--bg-inset);
    border-bottom: 1px solid var(--border-card);
    padding: 9px 12px;
    font-size: 11px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--text-faint);
  }
  .people-table thead th:first-child {
    border-top-left-radius: var(--radius-inner);
  }
  .people-table thead th:last-child {
    border-top-right-radius: var(--radius-inner);
    text-align: right;
  }
  .people-row td {
    padding: 9px 12px;
    border-bottom: 1px solid var(--border-soft);
    vertical-align: middle;
    font-size: 12.5px;
  }
  .people-row:last-child td {
    border-bottom: none;
  }
  .people-row:hover td {
    background: var(--bg-inset);
  }
  .people-row.expanded td {
    background: #f5f8fe;
    border-bottom-color: var(--border-card);
  }
  .row-expand-trigger {
    border: none;
    background: transparent;
    padding: 0;
    margin: 0;
    text-align: left;
    font: inherit;
    cursor: pointer;
    display: flex;
    flex-direction: column;
    gap: 1px;
    min-width: 0;
    width: 100%;
  }
  .person-name {
    font-size: 13px;
    font-weight: 600;
    color: var(--text-primary);
    line-height: 1.3;
  }
  .row-expand-trigger:hover .person-name {
    color: var(--accent-blue);
  }
  .person-role {
    font-size: 11.5px;
    color: var(--text-muted);
    line-height: 1.3;
  }
  .cell-pack {
    color: var(--text-muted);
    white-space: nowrap;
  }
  .cell-samples {
    white-space: nowrap;
  }
  .samples-pill {
    font-family: var(--font-mono);
    font-size: 11.5px;
    font-weight: 600;
    color: var(--text-primary);
    font-variant-numeric: tabular-nums;
  }
  .samples-empty {
    color: var(--text-faint);
  }
  .cell-actions {
    text-align: right;
    white-space: nowrap;
  }
  .row-actions {
    display: inline-flex;
    align-items: center;
    justify-content: flex-end;
    gap: 6px;
  }
  .btn-xs {
    font-size: 11.5px;
    padding: 4px 10px;
  }
  .row-play-btn {
    color: var(--accent-blue);
    border-color: #d6e3fb;
  }
  .row-play-btn:hover {
    background: #eff5ff;
    border-color: #b7cef9;
  }
  .row-play-btn.playing {
    background: var(--accent-blue);
    border-color: var(--accent-blue);
    color: #fff;
  }
  .people-detail-row td {
    padding: 0;
    border-bottom: 1px solid var(--border-card);
    background: var(--bg-inset);
  }
  .row-detail-panel {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 14px 16px;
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
  :global(.app-drawer:has(.pack-dropdown-popover) .app-drawer-body) {
    overflow-y: hidden;
  }
  .inline-person-form {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 14px;
    background: var(--bg-inset);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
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
    padding: 10px 12px;
    background: var(--bg-card);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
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
  .voice-consistency {
    display: flex;
    align-items: flex-start;
    gap: 7px;
    padding: 6px 8px;
    border-left: 2px solid var(--accent-amber);
    border-radius: 6px;
    background: var(--accent-amber-bg);
    font-size: 12px;
    line-height: 1.35;
    color: var(--text-primary);
  }
  .voice-consistency-dot {
    flex: 0 0 auto;
    width: 6px;
    height: 6px;
    margin-top: 4px;
    border-radius: 50%;
    background: var(--accent-amber);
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
    padding: 7px 10px;
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    background: var(--bg-card);
    transition: border-color 140ms ease, background 140ms ease;
  }
  .voice-card.playing {
    border-color: #b7cef9;
    background: #eff5ff;
  }
  .voice-card.suspect {
    border-color: #e6c675;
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
    background: #e8effc;
    color: var(--accent-blue);
  }
  .voice-btn.play:hover {
    background: #d8e5fb;
    transform: scale(1.08);
  }
  .voice-btn.play:active {
    transform: scale(0.95);
  }
  .voice-btn.play.playing {
    background: var(--accent-blue);
    color: #fff;
  }
  .voice-btn.del {
    color: var(--text-faint);
  }
  .voice-btn.del:hover {
    background: #fee2e2;
    color: var(--accent-rec);
    transform: scale(1.08);
  }
  .voice-btn.del:active {
    transform: scale(0.95);
  }
  @media (max-width: 720px) {
    .col-pack,
    .cell-pack {
      display: none;
    }
  }
  @media (max-width: 640px) {
    .people-search {
      width: 100%;
      flex: 1 1 100%;
    }
    .people-table thead {
      display: none;
    }
    .people-row {
      display: grid;
      grid-template-columns: minmax(0, 1fr) auto;
      gap: 6px 8px;
      padding: 10px 12px;
      border-bottom: 1px solid var(--border-soft);
    }
    .people-row td {
      padding: 0;
      border-bottom: none;
    }
    .people-row .cell-person {
      grid-column: 1 / -1;
    }
    .people-row .cell-samples {
      display: inline-flex;
      align-items: center;
    }
    .people-row .cell-status {
      display: none;
    }
    .people-row .cell-actions {
      grid-column: 2;
      justify-self: end;
    }
    .people-detail-row,
    .people-detail-row td {
      display: block;
      width: 100%;
    }
  }
</style>
