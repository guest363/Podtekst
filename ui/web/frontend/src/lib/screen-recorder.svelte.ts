// Состояние переключателя записи экрана.
// Захват экрана и склейка выполняются нативно на стороне Rust-ядра.
import { toast } from './toast.svelte.ts'

export type ScreenRecorderState = {
  enabled: boolean
  active: boolean
  error: string | null
}

export const screenRecorder = $state<ScreenRecorderState>({
  enabled: false,
  active: false,
  error: null,
})

export const toggleScreenCapture = (): boolean => {
  screenRecorder.enabled = !screenRecorder.enabled
  if (screenRecorder.enabled) {
    toast('Запись экрана включена')
  } else {
    toast('Запись экрана выключена')
  }
  return screenRecorder.enabled
}

export const cancelScreenSelection = (): void => {
  screenRecorder.enabled = false
  screenRecorder.active = false
  toast('Запись экрана выключена')
}
