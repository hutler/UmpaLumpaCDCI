<script lang="ts">
  import {channels, type Access, type Change, type Channel, type Delivery, type Project, type client} from './api.ts';
  let {api, access, projects, navigate, notify}: {
    api: ReturnType<typeof client>; access:Access; projects:Project[];
    navigate:(id:string)=>void; notify:(text:string,id:string)=>void;
  } = $props();
  const names = Object.keys(channels) as Channel[];
  const publisher = $derived(['admin','publisher'].includes(access.role));
  let project = $state('');
  let selected = $state<Channel>('qa');
  let all = $state<Delivery[]>([]);
  let chosen = $state('');
  let busy = $state(false);
  let pending = $state<{change:Change;source:Delivery}>();
  let error = $state('');
  let offline = $state('');
  const history = $derived(all.filter(r=>r.channel===selected));
  const head = $derived(history.find(r=>r.active));
  const green = $derived(all.filter(r=>r.channel==='latest-green' && r.available));
  const source = $derived(green.find(r=>r.id===chosen) ?? green[0]);
  const when = (r:Delivery) => new Date(r.created_at).toLocaleString();
  const message = (err:unknown) => err instanceof Error ? err.message : String(err);
  let epoch = 0;
  let previous: string|undefined;

  async function refresh(name:string) {
    const seq = ++epoch;
    try {
      const records = await api.deliveries(name);
      if (epoch!==seq) return;
      if (previous && records.some(r=>r.id===previous)) {
        for (const r of records.slice(0,records.findIndex(r=>r.id===previous)).reverse())
          notify(name+' · '+channels[r.channel]+' · '+r.action,r.run_id);
      }
      previous=records[0]?.id;
      all=records;
      offline='';
    } catch (e) { if (epoch===seq) offline=message(e); }
  }
  $effect(()=>{
    const name=project || projects[0]?.name;
    if (!name) return;
    project=name;
    previous=undefined;
    chosen=error=offline='';
    pending=undefined;
    all=[];
    void refresh(name);
    const interval=setInterval(()=>refresh(name),5000);
    return ()=>{++epoch; clearInterval(interval)};
  });

  function review(action:Change['action'], row:Delivery) {
    const base={project,channel:selected,expected_id:head?.id ?? null,request_id:crypto.randomUUID(),confirm:true} as const;
    const change:Change = action==='assign' ? {...base,action,run_id:row.run_id,sha256:row.sha256} :
      action==='rollback' ? {...base,action,target_id:row.id} : {...base,action};
    pending={change,source:row};
    error='';
    document.getElementById('review')?.scrollIntoView({block:'center'});
  }
  async function confirm() {
    if (!pending || busy) return;
    busy=true;
    error='';
    try {
      await api.change(pending.change);
      pending=undefined;
    } catch(e) { error=message(e); }
    finally { await refresh(project); busy=false; }
  }
  async function download(row:Delivery) {
    busy=true;
    error='';
    try {
      const blob=await api.channelFile(row);
      const a=document.createElement('a');
      a.href=URL.createObjectURL(blob);
      a.download=row.package.split(/[\\/]/).pop() || 'package';
      a.click();
      setTimeout(()=>URL.revokeObjectURL(a.href),60000);
    } catch(e) { error=message(e); }
    finally { busy=false; }
  }
</script>

<div class="summary heading">
  <h1>Delivery channels</h1>
  {#if projects.length}
    <select aria-label="Project" bind:value={project} disabled={busy}>
      {#each projects as item}<option value={item.name}>{item.name}</option>{/each}
    </select>
  {/if}
</div>
{#if offline}<p role="alert">{offline} Retrying…</p>{/if}
{#if !projects.length}
  <p>No registered build projects.</p>
{:else}
  <div class="strip">
    {#each names as name}
      {@const current=all.find(r=>r.channel===name && r.active)}
      <button disabled={busy} aria-pressed={selected===name} onclick={()=>{selected=name;pending=undefined;error=''}}>
        {channels[name]}
        {#if current}<code><span>●</span> {current.sha256.slice(0,12)}</code>
        {:else}<small>Unassigned</small>{/if}
      </button>
    {/each}
  </div>
  <div class="pane" id="review">
    <div class="summary">
      <h2>{channels[selected]}</h2>
      {#if head}<span class="badge succeeded">Active</span>{/if}
    </div>
    {#if head}
      <h1>{head.package}</h1>
      <p>{head.size.toLocaleString()} bytes · {when(head)} · {head.actor}</p>
      <code>SHA-256 {head.sha256}</code>
      <div class="row">
        <button class="primary" disabled={busy} onclick={()=>download(head!)}>Download package</button>
        <button onclick={()=>navigate(head!.run_id)}>Run {head.run_id.slice(0,8)} →</button>
        {#if publisher && selected!=='latest-green'}
          <button class="danger" disabled={busy} onclick={()=>review('clear',head!)}>Clear channel</button>
        {/if}
      </div>
      {#if head.size > 128*1024*1024}
        <p>For a streamed download with local SHA-256 verification use <code>smelter fetch {head.id} --out package</code></p>
      {/if}
    {:else}
      <p>{selected==='latest-green' ? 'Waiting for a trusted game build to pass its checks.' : 'No package assigned.'}</p>
    {/if}
    {#if publisher && selected!=='latest-green' && source && !pending}
      <div class="row set">
        <label for="green">Verified build</label>
        <select id="green" value={source.id} onchange={e=>chosen=e.currentTarget.value} disabled={busy}>
          {#each green as r}
            <option value={r.id}>{r.active ? 'Latest Green · ' : ''}{when(r)} · {r.sha256.slice(0,12)}</option>
          {/each}
        </select>
        <button disabled={busy || source.run_id===head?.run_id} onclick={()=>review('assign',source)}>Review assignment</button>
      </div>
    {/if}
    {#if pending}
      {@const stale=pending.change.expected_id!==(head?.id ?? null)}
      <div class="set">
        <h2>Confirm {pending.change.action} · {project} / {channels[selected]}</h2>
        <code>{pending.source.package} · SHA-256 {pending.source.sha256}</code>
        {#if selected==='qa'}
          <p>{pending.change.action==='clear' ? 'This does not withdraw a build already on Steam.' : 'A configured Steam publisher will deploy this build to the qa branch.'}</p>
        {/if}
        {#if stale}<p role="alert">Channel changed. Cancel and review the new version.</p>{/if}
        <div class="row">
          <button class="primary" disabled={busy || stale || !!offline} onclick={confirm}>Confirm {pending.change.action}</button>
          <button disabled={busy} onclick={()=>{pending=undefined;error=''}}>Cancel</button>
        </div>
      </div>
    {/if}
    {#if error}<p role="alert">{error}</p>{/if}
  </div>
  <h2>Channel history</h2>
  {#each history as r (r.id)}
    <div class="row entry">
      <span class="badge" class:succeeded={r.active}>{r.active ? 'Active' : r.action}</span>
      <div class="info"><strong>{when(r)}</strong> · {r.actor}<code title={r.sha256}>{r.package} · {r.sha256.slice(0,16)}</code></div>
      <button class="plain" onclick={()=>navigate(r.run_id)}>Run {r.run_id.slice(0,8)} →</button>
      {#if r.available && !r.active && r.action!=='clear'}
        <button disabled={busy} onclick={()=>download(r)}>Download</button>
        {#if publisher && selected!=='latest-green'}
          <button disabled={busy} onclick={()=>review('rollback',r)}>Restore</button>
        {/if}
      {:else if !r.available && r.action!=='clear'}<small>Removed</small>{/if}
    </div>
  {:else}<p>No assignments recorded.</p>{/each}
{/if}
<style>
  .heading {margin-bottom:20px; flex-wrap:wrap}
  .strip {display:grid; grid-template-columns:repeat(5,minmax(0,1fr)); gap:10px}
  .strip button {text-align:left; background:var(--panel); font-size:.96rem; padding:16px}
  .strip button[aria-pressed=true] {border-color:var(--accent); background:#2b231f}
  .strip small, code {display:block; color:var(--muted); font-size:.85rem; margin-top:5px; overflow-wrap:anywhere}
  .strip span {color:#72dfb7}
  .pane {margin:16px 0 28px; padding:clamp(16px,2.4vw,32px); background:var(--panel); border:1px solid var(--line); border-radius:12px; overflow-wrap:anywhere}
  .pane .summary {justify-content:flex-start; margin-bottom:12px}
  .pane .summary h2 {color:var(--accent)}
  .pane p {margin-block:5px}
  .row {display:flex; align-items:center; gap:10px; flex-wrap:wrap; margin-top:16px}
  .set,.entry {border-top:1px solid var(--line); padding-top:16px}
  .set {margin-top:22px}
  .info {flex:1; min-width:min(100%,225px); font-size:.9rem}
  select {min-width:0; max-width:100%; background:#0c0f13; color:inherit; font:inherit; border:1px solid var(--line); border-radius:7px; padding:8px 12px}
  label {margin:0 6px 0 0}
  @media(max-width:880px){.strip{grid-template-columns:repeat(2,minmax(0,1fr))}.strip button{padding:10px}.strip button:last-child{grid-column:span 2}}
</style>
