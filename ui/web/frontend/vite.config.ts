import { readFileSync } from 'node:fs'
import { svelte } from '@sveltejs/vite-plugin-svelte'
import type { ProxyOptions } from 'vite'
import { defineConfig } from 'vite'

const backendTarget = 'http://127.0.0.1:8765'

const devProxy: ProxyOptions = {
  target: backendTarget,
  changeOrigin: true,
  configure: (proxy) => {
    proxy.on('proxyReq', (proxyReq, req) => {
      const origin = req.headers.origin?.toLowerCase()
      const host = req.headers.host?.toLowerCase()
      if (origin && host && origin === `http://${host}`) {
        proxyReq.setHeader('origin', backendTarget)
      }
    })
  },
}

const readRecentChangelog = (limit = 7): string => {
  try {
    // На Windows checkout без eol=lf даёт CRLF и ломает побайтовый smoke статики.
    const raw = readFileSync(new URL('../../../CHANGELOG.md', import.meta.url), 'utf8').replace(
      /\r\n/g,
      '\n',
    )
    const blocks = raw.split(/(?=^## \[)/m).filter((s) => s.startsWith('## ['))
    return blocks.slice(0, limit).join('').trim()
  } catch {
    return ''
  }
}

// Локальное окно Tauri: та же раздача, что раньше (диск → вшитый fallback в Rust).
// Имена детерминированы (без хешей): CDN-кэширования нет, а Rust-манифест и диффы
// остаются статическими. Новым файлам — дописать include_bytes в mr-app/src/main.rs.
export default defineConfig({
  plugins: [svelte()],
  define: {
    __RECENT_CHANGELOG__: JSON.stringify(readRecentChangelog()),
  },
  base: '/',
  build: {
    outDir: '../static',
    emptyOutDir: true,
    rollupOptions: {
      output: {
        entryFileNames: 'js/app.js',
        chunkFileNames: 'js/[name].js',
        assetFileNames: (info) => {
          const n = info.names?.[0] ?? ''
          if (n.endsWith('.css')) return 'css/app[extname]'
          return 'assets/[name][extname]'
        },
      },
    },
  },
  server: {
    port: 5173,
    proxy: {
      '/api': devProxy,
      '/audio': devProxy,
    },
  },
})
