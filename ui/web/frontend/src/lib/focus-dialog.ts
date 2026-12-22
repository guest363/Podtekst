const FOCUSABLE =
  'button, [href], input, select, textarea, summary, audio[controls], [contenteditable="true"], [tabindex]:not([tabindex="-1"])'

// Вложение для модалок: фокус уходит в диалог при открытии, не выходит за его
// пределы по Tab и возвращается к элементу, который его открыл, при закрытии.
export const focusDialog = (node: HTMLElement): (() => void) => {
  const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null
  node.focus()
  const onKeydown = (e: KeyboardEvent): void => {
    if (e.key !== 'Tab') return
    const nodes = node.querySelectorAll<HTMLElement>(FOCUSABLE)
    if (nodes.length === 0) {
      e.preventDefault()
      node.focus()
      return
    }
    const first = nodes[0]
    const last = nodes[nodes.length - 1]
    if (e.shiftKey && (document.activeElement === first || document.activeElement === node)) {
      e.preventDefault()
      last.focus()
    } else if (!e.shiftKey && document.activeElement === last) {
      e.preventDefault()
      first.focus()
    }
  }
  node.addEventListener('keydown', onKeydown)
  return () => {
    node.removeEventListener('keydown', onKeydown)
    if (previous?.isConnected) previous.focus()
  }
}
