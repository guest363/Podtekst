export type ThemeMode = 'light' | 'dark' | 'system'

const THEME_KEY = 'mr_theme_v1'

const readStoredTheme = (): ThemeMode => {
  if (typeof localStorage === 'undefined') return 'light'
  try {
    const raw = localStorage.getItem(THEME_KEY)
    if (raw === 'dark' || raw === 'light' || raw === 'system') return raw
  } catch {}
  return 'light'
}

const resolveTheme = (mode: ThemeMode): 'light' | 'dark' => {
  if (mode === 'dark' || mode === 'light') return mode
  if (typeof window !== 'undefined' && window.matchMedia('(prefers-color-scheme: dark)').matches) {
    return 'dark'
  }
  return 'light'
}

export const themeState = $state<{ mode: ThemeMode; resolved: 'light' | 'dark' }>({
  mode: readStoredTheme(),
  resolved: resolveTheme(readStoredTheme()),
})

export const applyTheme = (mode: ThemeMode): void => {
  themeState.mode = mode
  const resolved = resolveTheme(mode)
  themeState.resolved = resolved
  if (typeof document !== 'undefined') {
    document.documentElement.dataset.theme = resolved
  }
  try {
    localStorage.setItem(THEME_KEY, mode)
  } catch {}
}

export const toggleTheme = (): void => {
  applyTheme(themeState.resolved === 'dark' ? 'light' : 'dark')
}

export const initTheme = (): (() => void) => {
  applyTheme(readStoredTheme())
  if (typeof window === 'undefined') return () => {}
  const mq = window.matchMedia('(prefers-color-scheme: dark)')
  const onChange = (): void => {
    if (themeState.mode === 'system') applyTheme('system')
  }
  mq.addEventListener('change', onChange)
  return () => mq.removeEventListener('change', onChange)
}
