<script lang="ts">
  import {ForbiddenError, type client, type Queue, type Run} from './api.ts';
  import {poll} from './poll.ts';
  import ModulePin from './ModulePin.svelte';

  let {api, run}: {api: ReturnType<typeof client>; run?: Run} = $props();
  let snapshot = $state<Queue>();
  let unavailable = $state('');
  const entry = $derived(snapshot?.waiting.find(item => item.run_id === run?.run_id));
  const offline = $derived(snapshot?.offline_agents ?? []);
  const noAgents = $derived(entry?.reasons.includes('no_agents'));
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
    accelerator_protocol: 'Agent needs accelerator API v1',
    accelerator_profile: 'Accelerator profile missing or invalid',
    accelerator_project: 'Project not approved for this profile',
    accelerator_stale: 'Accelerator readiness expired',
    accelerator_unavailable: 'Required accelerator unavailable',
    scheduling: 'Waiting for assignment',
  };
  const actions: Record<string,string> = {
    dependencies: 'Check the earlier steps in this pipeline.',
    busy: 'Wait for a matching agent to finish its current attempt.',
    maintenance: 'Check the maintenance window with the agent owner.',
    disk: 'Check free space on the workspace volume and review cleanup with the agent owner.',
    isolation: 'Check the dedicated isolated or trusted worker pool for this job.',
    protocol: 'Check agent and server versions.',
    extension: 'Ask the administrator to verify the pinned modules on the indicated agent.',
    accelerator_protocol: 'Check the trusted agent version and operating system.',
    accelerator_profile: 'Ask the agent owner to verify the profile name and run --probe-accelerators.',
    accelerator_project: 'Compare the approved project ID with smelter accelerator-project.',
    accelerator_stale: 'Check agent connectivity and clock synchronization.',
    accelerator_unavailable: 'Check the toolchain and pool access on the trusted agent.',
    scheduling: 'Wait for the next queue refresh.',
  };
  const hints = $derived([...new Set(entry?.reasons.filter(r=>r!=='no_agents').map(r=>
    actions[r] ?? 'Compare job requirements with each agent’s labels, tools and resources.'))]);
  function utc(ms?:number|null) {
    if (ms == null || !Number.isFinite(new Date(ms).getTime())) return 'unknown';
    return new Date(ms).toISOString().slice(0,19).replace('T',' ') + ' UTC';
  }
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
      unavailable = '';
    }, e => {
      snapshot = undefined;
      unavailable = e instanceof ForbiddenError ? e.message : 'Check your connection and access. Retrying…';
    });
    return monitor.stop;
  });
</script>

<div class="queue-panel">
  {#if unavailable}
    <p role="status">Queue details unavailable. {unavailable}</p>
  {:else if snapshot}
    {#if run && entry}
      <div class="wait" data-testid="queue-wait">
        <strong>Queued {duration(entry.wait_ms)}</strong>
        {#if entry.project}<code>Project {entry.project}</code>{/if}
        <code>{run.run_id.slice(0,8)}</code>
        {#if entry.accelerator}
          <code>{entry.accelerator.provider} · {entry.accelerator.profile} · {entry.accelerator.mode}</code>
        {/if}
        <span>{entry.reasons.map(reason => reasons[reason] ?? 'Waiting for assignment').join(' · ')}</span>
        {#if entry.disk}
          {@const disk = entry.disk}
          <div class="disk" data-testid="queue-disk">
            Agent <code>{disk.agent_id}</code>
            <div>Required {disk.required_mb} MiB · Free {disk.available_mb == null ? 'unknown' : disk.available_mb + ' MiB'}</div>
            <small>Measured {utc(disk.measured_at_ms)}</small>
          </div>
        {/if}
        {#each hints as hint}<small class="hint">{hint}</small>{/each}
        {#if noAgents && !offline.length}
          <small class="hint">Last contact unknown. Check the server address and registration with the agent owner.</small>
        {/if}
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
            <small>Last contact {utc(agent.last_seen_ms)}</small>
            <small>{agent.labels.join(' · ')}</small>
          </div>
        {:else}
          <p>No connected agents.</p>
        {/each}
      </div>
    </details>
    {#if offline.length}
      <details class="offline" open={noAgents} data-testid="offline-list">
        <summary>Offline · {snapshot.offline_total ?? offline.length}{#if (snapshot.offline_total ?? 0) > offline.length} · Showing {offline.length} most recent{/if}</summary>
        <div class="agents">
          {#each offline as agent (agent.id)}
            <div class="slot" data-offline-id={agent.id}>
              <code>{agent.id}</code>
              <span class="badge">{agent.revoked ? 'Revoked' : agent.draining ? 'Maintenance' : 'Offline'}</span>
              <small>Last contact {utc(agent.last_seen_ms)}</small>
              {#if agent.revoked}
                <small class="hint">Registration revoked. Contact the administrator.</small>
              {:else if agent.draining}
                <small class="hint">Check the maintenance window with the agent owner.</small>
              {:else if agent.last_seen_ms == null}
                <small class="hint">Confirm the agent’s identity and registration with its owner.</small>
              {:else}
                <small class="hint">If this machine is needed, check connectivity. If stopped, start the agent manually with its existing profile.</small>
              {/if}
            </div>
          {/each}
        </div>
      </details>
    {/if}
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
  .disk {width:100%; padding:8px 0; border-top:1px solid var(--line); line-height:1.55}
  .hint {width:100%; line-height:1.45}
  .offline {margin-top:8px}
  .slot>* {min-width:0; max-width:100%}
  code {color:var(--muted)}
  summary {cursor:pointer; color:var(--accent); font-size:.92rem}
  .agents {max-height:180px; overflow:auto; margin-top:10px}
  .slot {padding:8px 0; border-top:1px solid var(--line)}
</style>
