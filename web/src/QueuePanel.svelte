<script lang="ts">
  import type {client, Queue, Run} from './api.ts';
  import {poll} from './poll.ts';
  import ModulePin from './ModulePin.svelte';

  let {api, run}: {api: ReturnType<typeof client>; run?: Run} = $props();
  let snapshot = $state<Queue>();
  let unavailable = $state(false);
  const entry = $derived(snapshot?.waiting.find(item => item.run_id === run?.run_id));
  const reasons: Record<string, string> = {
    dependencies: 'Waiting for earlier steps',
    no_agents: 'No agents online',
    busy: 'All matching agents are busy',
    maintenance: 'Matching agent paused for maintenance',
    os: 'Operating system mismatch',
    labels: 'Missing required labels',
    tools: 'Missing tool or SDK version',
    gpu: 'GPU required',
    memory: 'Insufficient memory',
    disk: 'Insufficient disk space',
    isolation: 'Agent isolation mode mismatch',
    protocol: 'Agent needs a compatible version',
    extension: 'Agent needs the pinned extension',
    scheduling: 'Waiting for assignment',
  };
  function duration(ms: number) {
    const seconds = Math.floor(ms / 1000);
    if (seconds < 60) return seconds + 's';
    const minutes = Math.floor(seconds / 60);
    return minutes < 60 ? minutes + 'm ' + seconds % 60 + 's' : Math.floor(minutes / 60) + 'h ' + minutes % 60 + 'm';
  }

  $effect(() => {
    // Queue diagnostics are optional and must never hold up the live log.
    const monitor = poll(2000, api.queue, result => {
      snapshot = result;
      unavailable = false;
    }, () => {
      snapshot = undefined;
      unavailable = true;
    });
    return monitor.stop;
  });
</script>

<div class="queue-panel">
  {#if unavailable}
    <p>Queue details unavailable. Retrying…</p>
  {:else if snapshot}
    {#if run && entry}
      <div class="wait" data-testid="queue-wait">
        <strong>Queued {duration(entry.wait_ms)}</strong>
        <code>{run.run_id.slice(0,8)}</code>
        <span>{entry.reasons.map(reason => reasons[reason] ?? 'Waiting for assignment').join(' · ')}</span>
        {#if entry.missing_extensions?.length}
          <div class="needed">
            {#if entry.extension_agent_id}Agent <code>{entry.extension_agent_id}</code> · {/if}Wire {entry.extension_wire}
            {#each entry.missing_extensions as pin}
              <ModulePin {pin} />
            {/each}
          </div>
        {/if}
      </div>
    {/if}
    <details data-testid="agent-list">
      <summary>Agents · {snapshot.agents.length} online · {snapshot.agents.filter(agent => !agent.busy && !agent.draining).length} idle</summary>
      <div class="agents">
        {#each snapshot.agents as agent (agent.id)}
          <div class="slot">
            <code title={agent.id}>{agent.id.slice(0,8)}</code>
            <span class="badge" class:running={agent.busy} class:succeeded={!agent.busy && !agent.draining}>
              {agent.ready_to_stop ? 'Ready to stop' : agent.draining ? 'Draining' : agent.busy ? 'Busy' : 'Idle'}
            </span>
            {#if agent.attempt_id}<small title={agent.attempt_id}>Attempt {agent.attempt_id.slice(0,8)}</small>{/if}
            <span>{agent.os} · {agent.isolation ? 'Isolated' : 'Trusted'}</span>
            <small>{agent.labels.join(' · ')}</small>
          </div>
        {:else}
          <p>Connect an agent to start queued work.</p>
        {/each}
      </div>
    </details>
  {:else}
    <p>Checking agents…</p>
  {/if}
</div>

<style>
  .queue-panel {margin-bottom:18px; padding:14px 18px; background:var(--panel); border:1px solid var(--line); border-radius:12px}
  .wait, .slot {display:flex; align-items:center; gap:5px 14px; flex-wrap:wrap; overflow-wrap:anywhere}
  .wait {margin-bottom:8px}
  .wait strong {color:#ffd48a}
  .needed {width:100%; min-width:0}
  code {color:var(--muted)}
  summary {cursor:pointer; color:var(--accent); font-size:.92rem}
  .agents {max-height:180px; overflow:auto; margin-top:10px}
  .slot {padding:8px 0; border-top:1px solid var(--line)}
</style>
