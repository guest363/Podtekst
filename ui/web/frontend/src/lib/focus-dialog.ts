// Вложение для модалок: фокус уходит в диалог при открытии и возвращается
// к элементу, который его открыл, при закрытии.
export const focusDialog = (node: HTMLElement): (() => void) => {
  const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null
  node.focus()
  return () => {
    if (previous?.isConnected) previous.focus()
  }
}
