import { isVideoPath } from './api'

export type AppTab = 'studio' | 'kb' | 'people' | 'dict' | 'templates' | 'models' | 'system'

type UiState = {
  activeTab: AppTab
  donateOpen: boolean
  transcriptOpen: boolean
  currentTranscriptPath: string
  currentTranscriptIsVideo: boolean
  pendingSeekSec: number | null
  pendingTurn: number | null
}

export const ui: UiState = $state({
  activeTab: 'studio',
  donateOpen: false,
  transcriptOpen: false,
  currentTranscriptPath: '',
  currentTranscriptIsVideo: false,
  pendingSeekSec: null,
  pendingTurn: null,
})

export const selectTab = (tab: AppTab): void => {
  ui.activeTab = tab
  if (ui.transcriptOpen) {
    ui.transcriptOpen = false
    ui.currentTranscriptPath = ''
  }
  if (typeof window !== 'undefined') {
    const hash = tab === 'studio' ? '#/' : `#/${tab}`
    if (window.location.hash !== hash) {
      window.location.hash = hash
    }
  }
}

export const openTranscript = (
  path: string,
  isVideo?: boolean,
  seekSec?: number,
  turn?: number,
): void => {
  const vid = typeof isVideo === 'boolean' ? isVideo : isVideoPath(path)
  ui.currentTranscriptPath = path
  ui.currentTranscriptIsVideo = vid
  ui.pendingSeekSec = typeof seekSec === 'number' && Number.isFinite(seekSec) ? seekSec : null
  ui.pendingTurn = typeof turn === 'number' && Number.isInteger(turn) && turn >= 0 ? turn : null
  ui.transcriptOpen = true
  if (typeof window !== 'undefined') {
    const hash = `#/transcript?path=${encodeURIComponent(path)}&video=${vid ? '1' : '0'}`
    if (window.location.hash !== hash) {
      window.location.hash = hash
    }
  }
}

export const closeTranscript = (): void => {
  ui.transcriptOpen = false
  ui.currentTranscriptPath = ''
  if (typeof window !== 'undefined' && window.location.hash.startsWith('#/transcript')) {
    const targetHash = ui.activeTab === 'studio' ? '#/' : `#/${ui.activeTab}`
    window.location.hash = targetHash
  }
}

export const initRouting = (): (() => void) => {
  if (typeof window === 'undefined') return () => {}

  const syncFromHash = () => {
    const hash = window.location.hash
    if (hash.startsWith('#/transcript')) {
      const qIndex = hash.indexOf('?')
      if (qIndex !== -1) {
        const params = new URLSearchParams(hash.slice(qIndex))
        const path = params.get('path')
        const isVideo = params.get('video') === '1' || (path ? isVideoPath(path) : false)
        if (path) {
          ui.currentTranscriptPath = path
          ui.currentTranscriptIsVideo = isVideo
          ui.transcriptOpen = true
          return
        }
      }
    } else if (hash === '#/kb') {
      ui.activeTab = 'kb'
    } else if (hash === '#/people') {
      ui.activeTab = 'people'
    } else if (hash === '#/dict') {
      ui.activeTab = 'dict'
    } else if (hash === '#/templates') {
      ui.activeTab = 'templates'
    } else if (hash === '#/models') {
      ui.activeTab = 'models'
    } else if (hash === '#/system' || hash === '#/settings') {
      ui.activeTab = 'system'
    } else {
      ui.activeTab = 'studio'
    }

    if (ui.transcriptOpen) {
      ui.transcriptOpen = false
      ui.currentTranscriptPath = ''
    }
  }

  window.addEventListener('hashchange', syncFromHash)
  window.addEventListener('popstate', syncFromHash)
  syncFromHash()
  return () => {
    window.removeEventListener('hashchange', syncFromHash)
    window.removeEventListener('popstate', syncFromHash)
  }
}

type Handler = (data?: unknown) => void
const handlers = new Map<string, Handler[]>()

/** Без отписки в cleanup после N переходов одно событие даёт N запросов:
 *  поэтому возвращаем функцию снятия обработчика. */
export const on = (evt: string, fn: Handler): (() => void) => {
  const list = handlers.get(evt) ?? []
  list.push(fn)
  handlers.set(evt, list)
  return () => {
    const current = handlers.get(evt)
    if (!current) return
    const index = current.indexOf(fn)
    if (index >= 0) current.splice(index, 1)
  }
}

export const emit = (evt: string, data?: unknown): void => {
  for (const fn of handlers.get(evt) ?? []) fn(data)
}
