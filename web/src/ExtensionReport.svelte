<script lang="ts">
  import {onMount} from 'svelte';
  import type {client, ExtensionReport} from './api.ts';
  const {api, id, attempt}: {api:ReturnType<typeof client>; id:string; attempt:string} = $props();
  let report = $state<ExtensionReport>();
  let error = $state('');
  onMount(() => {
    const controller = new AbortController();
    api.extensionReport(id, attempt, controller.signal).then(data => {
      const file = data.result.evidence[0];
      if (file?.run_id !== id || file.attempt_id !== attempt) throw Error('Report attempt changed');
      report = data;
    }).catch(e => { if (!controller.signal.aborted) error = String(e); });
    return () => controller.abort();
  });
</script>

<section aria-label="Extension test report">
  <h2>Test summary · informational only</h2>
  {#if report}
    <p>{report.result.passed} passed · {report.result.failed} failed · {report.result.skipped} skipped</p>
    <details>
      <summary>{report.artifact} · {report.identity.id} v{report.identity.version}</summary>
      <p>Evidence SHA-256 <code>{report.result.evidence[0].sha256}</code></p>
      <p>Parser SHA-256 <code>{report.identity.sha256}</code></p>
    </details>
  {:else if error}
    <p role="alert">{error}</p>
  {:else}
    <p>Checking evidence…</p>
  {/if}
</section>

<style>
  section { min-width: 0; overflow-wrap: anywhere; margin: 18px 0 }
  summary { cursor: pointer; color: var(--muted) }
  code { font-size: .86rem }
</style>
