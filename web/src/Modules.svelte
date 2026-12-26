<script lang="ts">
  import {onMount} from 'svelte';
  import type {client, Inventory} from './api.ts';
  import ModulePin from './ModulePin.svelte';
  let {api,navigate}: {api:ReturnType<typeof client>;navigate:(id:string)=>void}=$props();
  let view=$state<Inventory>();
  let loading=$state(false);
  let failed=$state(false);
  let query=$state('');
  const match=(id:string)=>id.toLowerCase().includes(query.trim().toLowerCase());
  const reasons:Record<string,string>={
    no_online_agent:'No online agent outside maintenance',
    requirements_or_protocol:'Check platform, isolation, source provider and agent requirements',
    missing_pin_or_wire:'No matching agent has all required versions and protocol support',
    accelerator_protocol:'Check agent support for accelerator API v1',
    accelerator_profile:'Check accelerator profile name and version',
    accelerator_project:'Check accelerator project approval',
    accelerator_stale:'Check accelerator probe and clock synchronization',
    accelerator_unavailable:'Required accelerator is unavailable',
  };
  async function refresh(){
    loading=true;
    failed=false;
    try{view=await api.inventory()}
    catch{view=undefined;failed=true}
    finally{loading=false}
  }
  onMount(()=>{void refresh()});
</script>

<section class="inventory" aria-busy={loading}>
  <header>
    <h1>Modules</h1>
    <input type="search" aria-label="Filter by module ID" placeholder="Filter by module ID" bind:value={query}/>
    <button disabled={loading} onclick={refresh}>{loading?'Refreshing…':'Refresh'}</button>
  </header>
  {#if failed}<p role="alert">Cannot read module inventory. Check your connection and administrator access.</p>{/if}
  {#if view}
    <p>{view.guidance} This view is read-only. Availability covers registry pins only. Check local resource grants separately.</p>
    <h2>Jobs in progress</h2>
    {#each view.jobs.filter(j=>j.pins.some(p=>match(p.id))) as job}
      <article>
        <button class="plain" onclick={()=>navigate(job.run_id)}>{job.project??'Direct'} / {job.name} →</button>
        · {job.status} · {job.agents.compatible} compatible agents
        {#if job.agents.reason}<p class="warn">{reasons[job.agents.reason]}</p>{/if}
        {#if !job.available}<p class="warn">Server pin unavailable for retry</p>{/if}
        {#each job.pins as pin}<ModulePin {pin}/>{/each}
      </article>
    {:else}<p>No matching jobs.</p>{/each}
    <h2>Server registry</h2>
    {#if view.server}
      <div class="cards">
        {#each view.server.filter(r=>match(r.identity.id)) as row}
          <article>
            <strong class:warn={!row.enabled}>{row.enabled?'Active':'Disabled'}</strong>
            <ModulePin pin={row.identity}/>
            {#if row.previous.length || row.archived.length}
              <details><summary>Previous {row.previous.length} · Archived {row.archived.length}</summary>
                {#each row.previous as pin}Previous<ModulePin {pin}/>{/each}
                {#each row.archived as pin}Archived<ModulePin {pin}/>{/each}
              </details>
            {/if}
          </article>
        {:else}<p>No matching modules.</p>{/each}
      </div>
    {:else}<p class="warn">Server registry unavailable. Check it locally.</p>{/if}
    <h2>Registered projects</h2>
    {#each view.projects.filter(p=>!p.modules || p.modules.some(m=>match(m.id))) as project}
      <article><strong>{project.project}</strong>
        {#if project.modules}
          {#each project.modules.filter(m=>match(m.id)) as m}
            {#if m.pin}<ModulePin pin={m.pin}/>{:else}<p class="warn">{m.kind} · {m.id} disabled or unavailable</p>{/if}
          {/each}
        {:else}<p class="warn">Cannot inspect project. Check its configuration locally.</p>{/if}
      </article>
    {:else}<p>No matching project dependencies.</p>{/each}
    <h2>Saved plans</h2>
    {#each view.history.filter(h=>match(h.pin.id)) as h}
      <article><strong>{h.project??'Direct'}</strong> · {h.count} plans · latest <code>{h.latest}</code>
        {#if !h.available}<span class="warn"> · Unavailable for retry</span>{/if}
        <ModulePin pin={h.pin}/>
      </article>
    {:else}<p>No matching saved plans.</p>{/each}
    <h2>Agent capabilities</h2>
    <p>Last reported versions for source and step modules. Offline records may be stale.</p>
    <div class="cards">
      {#each view.agents as node}
        <article>
          <strong>{node.revoked?'Revoked':node.online?'Online':'Offline'}</strong>
          {node.draining?' · Maintenance':''} · <code>{node.id}</code>
          <p>Wire {node.wire??'unknown'} · {node.status??'legacy or unknown'}{node.snapshot?' · Snapshot support':''}</p>
          {#each node.modules.filter(p=>match(p.id)) as pin}<ModulePin {pin}/>
          {:else}<p>No matching versions advertised.</p>{/each}
        </article>
      {:else}<p>No registered agents.</p>{/each}
    </div>
    <h2>Publisher</h2>
    <p>Independent publisher inventory is unknown. Check the publisher locally before changing a delivery module.</p>
    {#each view.publisher.targets.filter(t=>match(t.pin.id)) as t}
      <article>Configured · {t.project} / {t.target}<ModulePin pin={t.pin}/></article>
    {/each}
    {#each view.publisher.deliveries.filter(d=>match(d.pin.id)) as d}
      <article>{d.status} · {d.project} / {d.target} · <code>{d.operation}</code><ModulePin pin={d.pin}/></article>
    {:else}<p>No matching deliveries awaiting completion or verification.</p>{/each}
  {/if}
</section>

<style>
  .inventory {max-width:1100px;margin:2rem auto;overflow-wrap:anywhere}
  header {display:flex;align-items:center;gap:12px;flex-wrap:wrap}
  h1 {margin-right:auto}
  h2 {margin:1.75rem 0 .75rem}
  input {min-width:0;max-width:100%}
  .cards {display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,390px),1fr));gap:10px}
  article {border:1px solid var(--line);border-radius:8px;padding:14px;min-width:0;margin-bottom:8px}
  p {color:var(--muted);line-height:1.55}
  .warn {color:#ffca76}
  summary {cursor:pointer}
</style>
