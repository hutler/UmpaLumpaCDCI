<script lang="ts">
  import {onDestroy} from 'svelte';
  import {type client, type RunFile} from './api.ts';
  import {isDump, maxBrowserBytes, verifyArtifact} from './artifact.ts';

  let {api,file}:{api:ReturnType<typeof client>;file:RunFile}=$props();
  let current=$state<AbortController>();
  let received=$state<number>();
  let status=$state('');
  let error=$state('');
  const large=$derived(file.size>maxBrowserBytes);
  const dump=$derived(isDump(file.path));

  async function download() {
    if (current || large) return;
    if (dump && !confirm('This dump may contain secrets from process memory. Save only to a private location. Continue?')) return;
    const controller=new AbortController();
    const {signal}=controller;
    current=controller;
    received=undefined;
    status=error='';
    try {
      const response=await api.artifact(file,signal);
      const blob=await verifyArtifact(file,response,signal,n=>received=n);
      signal.throwIfAborted();
      const a=document.createElement('a');
      a.href=URL.createObjectURL(blob);
      a.download=file.path.split(/[\\/]/).pop() || 'artifact.bin';
      setTimeout(()=>URL.revokeObjectURL(a.href),60000);
      a.click();
      status='Browser verified size and SHA-256. Save requested.';
    } catch (e) {
      if (signal.aborted) status='Download cancelled.';
      else error=e instanceof Error?e.message:'Download interrupted.';
    } finally { current=undefined; }
  }
  onDestroy(()=>current?.abort());
</script>

<div class="artifact" data-testid="artifact">
  <div class="summary">
    <strong>{file.path} · {file.size.toLocaleString()} bytes</strong>
    {#if current}
      <button onclick={()=>current?.abort()}>Cancel download</button>
    {:else if !large}
      <button onclick={download}>Download file</button>
    {/if}
  </div>
  <code>SHA-256 {file.sha256}</code>
  <small>Attempt {file.attempt_id}</small>
  {#if dump}<p class="warning">Memory dump may contain secrets. Keep it private.</p>{/if}
  {#if large}
    <p>Over 128 MiB. Use the CLI to stream the file and verify its SHA-256 (PowerShell).</p>
    <code>smelter --role reader download --out ./artifact.bin -- {file.run_id} '{file.path.replaceAll("'","''")}'</code>
  {:else if current}
    <div role="status">
      {#if received===undefined}
        Waiting for server verification…
      {:else}
        Server verified SHA-256 · {received.toLocaleString()} / {file.size.toLocaleString()} bytes
        <progress value={received} max={Math.max(1,file.size)}></progress>
        {#if received===file.size}Checking in browser…{/if}
      {/if}
    </div>
  {:else if error}<p role="alert">{error}</p>
  {:else if status}<p role="status">{status}</p>{/if}
</div>

<style>
  .artifact {margin:12px 0; overflow-wrap:anywhere; border-top:1px solid var(--line); padding-top:10px}
  .summary {flex-wrap:wrap}
  code,small,progress {display:block;margin:6px 0}
  progress {width:100%;accent-color:var(--accent)}
  .warning {font-weight:600}
</style>
