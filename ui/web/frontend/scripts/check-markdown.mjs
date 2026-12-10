import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = join(dirname(fileURLToPath(import.meta.url)), '..')
const source = readFileSync(join(root, 'src/lib/markdown.ts'), 'utf8')
const require = createRequire(import.meta.url)
const ts = require('typescript')
const { outputText } = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
  fileName: 'markdown.ts',
})
const moduleUrl = `data:text/javascript;base64,${Buffer.from(outputText).toString('base64')}`
const { inline, renderMarkdown } = await import(moduleUrl)

assert.equal(inline('**a`b**c`'), '**a<code>b**c</code>')
assert.equal(
  inline('`**not bold** [x](https://example.com)`'),
  '<code>**not bold** [x](https://example.com)</code>',
)
assert.equal(inline('**`code`**'), '<b><code>code</code></b>')
assert.equal(inline('`$` и `$&`'), '<code>$</code> и <code>$&amp;</code>')
assert.equal(
  inline('[link](https://example.com/a?x=1&y=2)'),
  '<a href="https://example.com/a?x=1&amp;y=2" target="_blank" rel="noopener noreferrer">link</a>',
)
assert.equal(inline('**&0;`x`**'), '<b>&amp;0;<code>x</code></b>')

assert.equal(
  renderMarkdown('До\n```ts\nconst x = 1 < 2 && "**y**"\n\n  const z = `a`\n```\nПосле'),
  '<p>До</p><pre><code>const x = 1 &lt; 2 &amp;&amp; &quot;**y**&quot;\n\n  const z = `a`</code></pre><p>После</p>',
)
assert.equal(renderMarkdown('```\n# Заголовок\n---'), '<pre><code># Заголовок\n---</code></pre>')

console.log('markdown: OK')
