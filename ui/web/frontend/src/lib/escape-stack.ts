// Стопка слоёв для Escape: закрывается только верхний. Обработчики ниже по
// стопке видят `defaultPrevented` и молчат, поэтому одно нажатие не закрывает
// модалку вместе со страницей под ней.
type EscapeLayer = { close: () => void }

const layers: EscapeLayer[] = []

export const pushEscapeLayer = (close: () => void): (() => void) => {
  const layer: EscapeLayer = { close }
  layers.push(layer)
  return () => {
    const index = layers.indexOf(layer)
    if (index >= 0) layers.splice(index, 1)
  }
}

export const consumeEscape = (e: KeyboardEvent): boolean => {
  if (e.key !== 'Escape' || e.defaultPrevented) return false
  const top = layers[layers.length - 1]
  if (!top) return false
  e.preventDefault()
  top.close()
  return true
}
