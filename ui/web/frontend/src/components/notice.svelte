<script lang="ts">
import type { Snippet } from 'svelte'

type Props = {
  tone?: 'warn' | 'info' | 'error'
  role?: 'status' | 'alert'
  children: Snippet
}

let { tone = 'warn', role, children }: Props = $props()
let resolvedRole = $derived(role ?? (tone === 'error' ? 'alert' : 'status'))
</script>

<div class="ui-notice {tone}" role={resolvedRole}>
  {@render children()}
</div>

<style>
  .ui-notice {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
    min-width: 0;
    max-width: 100%;
    box-sizing: border-box;
    overflow-wrap: anywhere;
    padding: 8px 12px;
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-inner);
    background: var(--bg-inset);
    color: var(--text-muted);
    font-size: 12px;
    line-height: 1.45;
  }
  .ui-notice.warn {
    border-color: var(--accent-amber-border);
    background: var(--accent-amber-bg);
    color: var(--accent-amber);
  }
  .ui-notice.error {
    border-color: var(--accent-rec-border);
    background: var(--accent-rec-bg);
    color: var(--accent-rec);
  }
</style>
