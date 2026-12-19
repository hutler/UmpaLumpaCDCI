<script lang="ts">
  import type {Pin} from './api.ts';
  let {pin, recipe, revision, tree}: {
    pin: Pin; recipe?: string; revision?: string; tree?: string;
  } = $props();
</script>

<div class="module" data-testid="module-pin">
  <div class="identity">
    <strong>{pin.kind}</strong>
    <code>{pin.id}</code>
    <code>v{pin.version}</code>
    {#if recipe}<span>Recipe <code>{recipe}</code></span>{/if}
    {#if revision}<span>Revision <code>{revision}</code></span>{/if}
  </div>
  <div>SHA-256 <code class="digest">{pin.sha256}</code></div>
  {#if tree}<div>Tree SHA-256 <code class="digest">{tree}</code></div>{/if}
</div>

<style>
  .module {margin:12px 0; padding:10px 14px; background:var(--panel); border-left:3px solid var(--line);
    border-radius:4px; color:var(--muted); font-size:.81rem; overflow-wrap:anywhere; min-width:0}
  .identity {display:flex; align-items:baseline; gap:4px 12px; flex-wrap:wrap; margin-bottom:4px}
  strong {color:var(--accent); text-transform:uppercase; letter-spacing:.08em; font-size:.75rem}
  code {color:#e2e7ec}
  .digest {font-size:.82rem; user-select:all; cursor:text}
</style>
