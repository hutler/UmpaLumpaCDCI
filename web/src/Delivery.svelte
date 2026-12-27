<script lang="ts">
  import {onDestroy} from 'svelte';
  import {channels, ConflictError, ForbiddenError, localPackageLimit, staleReview, type Access, type Change, type Channel, type ChannelSnapshot, type Delivery, type Project, type client} from './api.ts';
  import {poll} from './poll.ts';
  import Destinations from './Destinations.svelte';
  let {api, access, projects, navigate, notify}: {
    api: ReturnType<typeof client>; access:Access; projects:Project[];
    navigate:(id:string)=>void; notify:(text:string,id:string)=>void;
  } = $props();
  const names = Object.keys(channels) as Channel[];
  const publisher = $derived(['admin','publisher'].includes(access.role));
  let project = $derived(projects[0]?.name ?? '');
  let selected = $state<Channel>('qa');
  let data = $state<ChannelSnapshot>();
  let pages = $state<string[]>([]);
  let builds = $state<string[]>([]);
  let chosen = $state('');
  let busy = $state(false);
  let transfer = $state<{row:Delivery; controller:AbortController}>();
  let received = $state(0);
  let receipt = $state('');
  onDestroy(()=>transfer?.controller.abort());
  let pending = $state<{change:Change;source:Delivery}>();
  let error = $state('');
  let offline = $state('');
  let synced = $state<Date>();
  let conflict = $state(false);
  const history = $derived(data?.history.items ?? []);
  const head = $derived(data?.heads.find(r=>r.channel===selected));
  const stale = $derived(!!pending && staleReview(pending.change, head, conflict));
  const green = $derived(data?.green.items ?? []);
  const source = $derived(green.find(r=>r.id===chosen) ?? green[0]);
  const when = (r:Delivery) => new Date(r.created_at).toLocaleString();
  const message = (err:unknown) => err instanceof Error ? err.message : String(err);
  let monitor: ReturnType<typeof poll>;
  let previous: {name:string;heads:Delivery[]} | undefined;
  function choose(channel:Channel) {
    receipt='';
    selected=channel;
    pages=[];
    builds=[];
    pending=undefined;
    error='';
  }
  $effect(()=>{
    const name=project;
    if (!name) return;
    const channel=selected;
    const before=pages.at(-1), greenBefore=builds.at(-1);
    chosen=error=offline='';
    pending=undefined;
    synced=undefined;
    data=undefined;
    monitor=poll(5000, signal=>api.channelSnapshot(name,channel,before,greenBefore,signal), records=>{
      if (previous?.name===name) {
        for (const key of names) {
          const old=previous.heads.find(r=>r.channel===key);
          const current=records.heads.find(r=>r.channel===key);
          if (current && current.id!==old?.id) notify(name+' · '+channels[key]+' · '+current.action,current.run_id);
          if (old && !current) notify(name+' · '+channels[key]+' · clear',old.run_id);
        }
      }
      previous={name,heads:records.heads};
      data=records;
      synced=new Date();
      offline='';
    }, e=>{
      if (e instanceof ForbiddenError) {
        transfer?.controller.abort();
        data=previous=pending=synced=undefined;
        chosen=receipt=error='';
      }
      offline=message(e)+(e instanceof ForbiddenError ? '' : ' Retrying…');
    });
    return monitor.stop;
  });

  function review(action:Change['action'], row:Delivery) {
    conflict=false;
    const base={project,channel:selected,expected_id:head?.id ?? null,request_id:crypto.randomUUID(),confirm:true} as const;
    const change:Change = action==='assign' ? {...base,action,run_id:row.run_id,sha256:row.sha256} :
      action==='rollback' ? {...base,action,target_id:row.id} : {...base,action};
    pending={change,source:row};
    error='';
    document.getElementById('review')?.scrollIntoView({block:'center'});
  }
  async function confirm() {
    if (!pending || busy || offline || stale || !synced) return;
    busy=true;
    error='';
    try {
      await api.change(pending.change);
      pending=undefined;
    } catch(e) {
      conflict=e instanceof ConflictError;
      error=message(e);
    }
    finally { await monitor.refresh(); busy=false; }
  }
  async function download(row:Delivery) {
    if (busy) return;
    const controller=new AbortController();
    transfer={row,controller};
    received=0;
    busy=true;
    receipt=error='';
    try {
      const blob=await api.channelFile(row,controller.signal,n=>received=n);
      controller.signal.throwIfAborted();
      const a=document.createElement('a');
      a.href=api.downloadUrl(blob);
      a.download=row.package.split(/[\\/]/).pop() || 'package';
      a.click();
      receipt='Save requested for '+row.id+'. '+(row.size>localPackageLimit
        ? 'Server verified SHA-256. Browser checked size only.' : 'Browser verified size and SHA-256.');
    } catch(e) {
      if (controller.signal.aborted) receipt='Download cancelled.';
      else error=message(e);
    } finally { transfer=undefined; busy=false; }
  }
</script>

{#snippet packageInfo(item:Delivery)}
  <code>Assignment {item.id} · {item.size.toLocaleString()} bytes</code>
  <code>SHA-256 {item.sha256}</code>
  {#if item.size>localPackageLimit}
    <p>Server verifies SHA-256. Browser checks size only. For a local checksum, stream to a new file</p>
    <code>smelter --role reader fetch {item.id} --out package-{item.id}.zip</code>
  {/if}
{/snippet}

<div class="summary heading">
  <h1>Delivery channels</h1>
  {#if projects.length}
    <select aria-label="Project" bind:value={project} onchange={()=>choose('qa')} disabled={busy}>
      {#each projects as item}<option value={item.name}>{item.name}</option>{/each}
    </select>
  {/if}
</div>
{#if !projects.length}
  <p>No registered build projects.</p>
{:else}
  <div data-testid="channel-sync" class="sync">
    {#if synced}
      <small>Last synced <time datetime={synced.toISOString()}>{synced.toLocaleString()}</time></small>
    {:else if !offline}
      <p role="status">Loading channels…</p>
    {/if}
    {#if offline}<p role="alert">{offline} {synced ? 'Showing the last synced assignments.' : ''}</p>{/if}
  </div>
{/if}
{#if projects.length && synced}
  <div class="strip">
    {#each names as name}
      {@const current=data?.heads.find(r=>r.channel===name)}
      <button disabled={busy} aria-pressed={selected===name} onclick={()=>choose(name)}>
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
      <p>{when(head)} · {head.actor}</p>
      {@render packageInfo(head)}
      <div class="row">
        <button class="primary" disabled={busy} onclick={()=>download(head!)}>Download package</button>
        <button onclick={()=>navigate(head!.run_id)}>Run {head.run_id.slice(0,8)} →</button>
        {#if publisher && selected!=='latest-green'}
          <button class="danger" disabled={busy || !!offline} onclick={()=>review('clear',head!)}>Clear channel</button>
        {/if}
      </div>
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
        <button disabled={busy || !!offline || source.run_id===head?.run_id} onclick={()=>review('assign',source)}>Review assignment</button>
      </div>
    {/if}
    {#if publisher && selected!=='latest-green' && !pending && (builds.length || data?.green.next)}
      <div class="row">
        {#if builds.length}<button disabled={busy} onclick={()=>builds.pop()}>Newer builds</button>{/if}
        {#if data?.green.next}<button disabled={busy} onclick={()=>builds.push(data!.green.next!)}>Older builds</button>{/if}
      </div>
    {/if}
    {#if pending}
      <div class="set">
        <h2>Confirm {pending.change.action} · {project} / {channels[selected]}</h2>
        <code>{pending.source.package} · SHA-256 {pending.source.sha256}</code>
        {#if selected==='qa'}
          <p>{pending.change.action==='clear' ? 'This does not withdraw external builds.' : 'Multi-target delivery needs separate approval. A legacy Steam watcher can publish this assignment automatically.'}</p>
        {/if}
        {#if stale}<p role="alert">Channel changed. Cancel and review the new version.</p>{/if}
        <div class="row">
          <button class="primary" disabled={busy || stale || !!offline} onclick={confirm}>Confirm {pending.change.action}</button>
          <button disabled={busy} onclick={()=>{pending=undefined;error=''}}>Cancel</button>
        </div>
      </div>
    {/if}
    {#if transfer}
      <div class="row" data-testid="package-transfer">
        <code>Downloading {transfer.row.package} · {transfer.row.id}</code>
        <progress aria-label="Download progress" max={transfer.row.size || 1} value={received}></progress>
        <span>{received.toLocaleString()} / {transfer.row.size.toLocaleString()} bytes</span>
        <button onclick={()=>transfer?.controller.abort()}>Cancel download</button>
      </div>
    {/if}
    {#if receipt}<p role="status">{receipt}</p>{/if}
    {#if error}<p role="alert">{error}</p>{/if}
  </div>
  {#if selected==='qa' && !pending}
    {#key project + '/' + (head?.id ?? '')}
      <Destinations {api} {project} {publisher} {head} {navigate} disabled={busy || !!offline} />
    {/key}
  {/if}
  <div class="summary">
    <h2>Channel history</h2>
    <div class="row">
      {#if pages.length}<button disabled={busy || !!pending} onclick={()=>pages.pop()}>Newer assignments</button>{/if}
      {#if data?.history.next}<button disabled={busy || !!pending} onclick={()=>pages.push(data!.history.next!)}>Older assignments</button>{/if}
    </div>
  </div>
  {#each history as r (r.id)}
    <div class="row entry">
      <span class="badge" class:succeeded={r.active}>{r.active ? 'Active' : r.action}</span>
      <div class="info">
        <strong>{when(r)}</strong> · {r.actor}
        <code>{r.package}</code>
        {#if r.action!=='clear'}{@render packageInfo(r)}{/if}
      </div>
      <button class="plain" onclick={()=>navigate(r.run_id)}>Run {r.run_id.slice(0,8)} →</button>
      {#if r.available && !r.active && r.action!=='clear'}
        <button disabled={busy} onclick={()=>download(r)}>Download</button>
        {#if publisher && selected!=='latest-green'}
          <button disabled={busy || !!offline} onclick={()=>review('rollback',r)}>Restore</button>
        {/if}
      {:else if !r.available && r.action!=='clear'}<small>Removed</small>{/if}
    </div>
  {:else}<p>No assignments recorded.</p>{/each}
{/if}
<style>
  .sync {margin-bottom:14px}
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
