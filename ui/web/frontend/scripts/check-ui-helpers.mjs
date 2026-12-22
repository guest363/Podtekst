import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = join(dirname(fileURLToPath(import.meta.url)), '..')
const require = createRequire(import.meta.url)
const ts = require('typescript')

const importTs = async (relPath) => {
  const source = readFileSync(join(root, relPath), 'utf8')
  const { outputText } = ts.transpileModule(source, {
    compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
    fileName: relPath,
  })
  const moduleUrl = `data:text/javascript;base64,${Buffer.from(outputText).toString('base64')}`
  return import(moduleUrl)
}

const makeResponse = (chunks, onCancel) => {
  let idx = 0
  const stream = new ReadableStream({
    pull(controller) {
      if (idx < chunks.length) {
        controller.enqueue(chunks[idx++])
      } else {
        controller.close()
      }
    },
    cancel() {
      onCancel?.()
    },
  })
  return new Response(stream)
}

const makeKeyEvent = (key, extra = {}) => ({
  key,
  shiftKey: false,
  defaultPrevented: false,
  preventDefault() {
    this.defaultPrevented = true
  },
  ...extra,
})

const { readEventStream } = await importTs('src/lib/event-stream.ts')
const { pushEscapeLayer, consumeEscape } = await importTs('src/lib/escape-stack.ts')
const { focusDialog } = await importTs('src/lib/focus-dialog.ts')

// 1. readEventStream: chunked UTF-8, CRLF, EOF without trailing newline
{
  const enc = new TextEncoder()
  const payload = enc.encode('event: token\r\ndata: Привет\r\n\r\ndata: мир')
  const splitAt = payload.indexOf(0xd0) + 1
  const frames = []
  await readEventStream(
    makeResponse([payload.subarray(0, splitAt), payload.subarray(splitAt)]),
    (name, data) => {
      frames.push([name, data])
    },
  )
  assert.deepEqual(frames, [
    ['token', 'Привет'],
    ['message', 'мир'],
  ])
}

// 2. readEventStream: early stop cancels stream
{
  const enc = new TextEncoder()
  let cancelled = false
  const frames = []
  const res = makeResponse(
    [enc.encode('data: first\n\ndata: second\n\n'), enc.encode('data: third\n\n')],
    () => {
      cancelled = true
    },
  )
  await readEventStream(res, (name, data) => {
    frames.push([name, data])
    return true
  })
  assert.deepEqual(frames, [['message', 'first']])
  assert.equal(cancelled, true)
}

// 3. escape-stack: empty stack, LIFO, defaultPrevented, non-top removal
{
  const emptyEv = makeKeyEvent('Escape')
  assert.equal(consumeEscape(emptyEv), false)
  assert.equal(emptyEv.defaultPrevented, false)

  const closed = []
  const pop1 = pushEscapeLayer(() => closed.push(1))
  const pop2 = pushEscapeLayer(() => closed.push(2))
  const pop3 = pushEscapeLayer(() => closed.push(3))

  const prevented = makeKeyEvent('Escape', { defaultPrevented: true })
  assert.equal(consumeEscape(prevented), false)
  assert.deepEqual(closed, [])

  pop2()

  const ev1 = makeKeyEvent('Escape')
  assert.equal(consumeEscape(ev1), true)
  assert.equal(ev1.defaultPrevented, true)
  assert.deepEqual(closed, [3])

  pop3()

  const ev2 = makeKeyEvent('Escape')
  assert.equal(consumeEscape(ev2), true)
  assert.deepEqual(closed, [3, 1])

  pop1()
}

// 4. focusDialog: disconnected previous element is not refocused, Tab traps inside dialog
{
  const prevDescriptor = Object.getOwnPropertyDescriptor(globalThis, 'document')
  const prevHtmlElement = Object.getOwnPropertyDescriptor(globalThis, 'HTMLElement')

  class FakeElement {
    constructor(isConnected = true) {
      this.isConnected = isConnected
      this.focused = 0
      this.listeners = new Map()
      this.children = []
    }
    focus() {
      this.focused += 1
      fakeDoc.activeElement = this
    }
    addEventListener(type, fn) {
      this.listeners.set(type, fn)
    }
    removeEventListener(type, fn) {
      if (this.listeners.get(type) === fn) this.listeners.delete(type)
    }
    querySelectorAll() {
      return this.children
    }
    dispatch(type, ev) {
      this.listeners.get(type)?.(ev)
    }
  }

  const fakeDoc = { activeElement: null }
  Object.defineProperty(globalThis, 'HTMLElement', { value: FakeElement, configurable: true })
  Object.defineProperty(globalThis, 'document', { value: fakeDoc, configurable: true })

  try {
    const prev = new FakeElement(true)
    const dialog = new FakeElement(true)
    const first = new FakeElement(true)
    const last = new FakeElement(true)
    dialog.children = [first, last]
    fakeDoc.activeElement = prev

    const cleanup = focusDialog(dialog)
    assert.equal(dialog.focused, 1)
    assert.equal(fakeDoc.activeElement, dialog)

    const shiftFromDialog = makeKeyEvent('Tab', { shiftKey: true })
    dialog.dispatch('keydown', shiftFromDialog)
    assert.equal(shiftFromDialog.defaultPrevented, true)
    assert.equal(fakeDoc.activeElement, last)

    const tabFromLast = makeKeyEvent('Tab')
    dialog.dispatch('keydown', tabFromLast)
    assert.equal(tabFromLast.defaultPrevented, true)
    assert.equal(fakeDoc.activeElement, first)

    prev.isConnected = false
    cleanup()
    assert.equal(prev.focused, 0)
    assert.equal(dialog.listeners.has('keydown'), false)
  } finally {
    if (prevDescriptor) Object.defineProperty(globalThis, 'document', prevDescriptor)
    else delete globalThis.document
    if (prevHtmlElement) Object.defineProperty(globalThis, 'HTMLElement', prevHtmlElement)
    else delete globalThis.HTMLElement
  }
}

console.log('ui-helpers: OK')
