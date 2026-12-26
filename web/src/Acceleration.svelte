<script lang="ts">
  import type {Accelerator, Run, Status} from './api.ts';
  let {spec, summary, status}: {spec: Accelerator; summary: Run['acceleration']; status: Status} = $props();
</script>

<section aria-label="Build acceleration" data-testid="acceleration">
  <div>
    <strong>{spec.provider.toUpperCase()} · {spec.profile}</strong>
    <span>{spec.mode}</span>
    {#if spec.pin}
      <code title={spec.pin.sha256}>v{spec.pin.version} · {spec.pin.sha256.slice(0, 10)}</code>
    {/if}
  </div>
  {#if summary?.started}
    {#if summary.fallback}<small>Local fallback · Provider unavailable before launch</small>{/if}
    <div>
      <strong>Remote {summary.remote ?? '—'}</strong>
      <span>Local {summary.local ?? '—'}</span>
      <span>Cached {summary.cached ?? '—'}</span>
      <span>Retries {summary.retried ?? '—'}</span>
      <span>{(summary.duration_ms / 1000).toFixed(2)} s</span>
    </div>
    {#if summary.incomplete}<small>Partial report · Unavailable counts are shown as —</small>{/if}
  {:else if summary}
    <small>Build process did not start</small>
  {:else if status === 'lost'}
    <small>Outcome unknown · Verify remote leases before retrying</small>
  {:else if status !== 'queued' && status !== 'running' && status !== 'cancelling'}
    <small>No action report available</small>
  {/if}
</section>

<style>
  section { border-left: 3px solid currentColor; padding-left: .75rem; margin-block: .65rem; font-size: .86rem; }
  div { display: flex; flex-wrap: wrap; gap: .2rem 1rem; line-height: 1.65; }
  span, code { font-variant-numeric: tabular-nums; }
  small { display: block; font-size: .8rem; }
</style>
