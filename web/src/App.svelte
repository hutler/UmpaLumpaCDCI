<script lang="ts">
  import { tick, onDestroy } from 'svelte';
  import Diagnostics from './Diagnostics.svelte';
  import ExtensionReport from './ExtensionReport.svelte';
  import GameReport from './GameReport.svelte';
  import Delivery from './Delivery.svelte';
  import QueuePanel from './QueuePanel.svelte';
  import Acceleration from './Acceleration.svelte';
  import ModulePin from './ModulePin.svelte';
  import Templates from './Templates.svelte';
  import Modules from './Modules.svelte';
  import { attempts, fillGap, gapAnchor, mergeHistory, reconcile } from './history.ts';
  import ArtifactFile from './ArtifactFile.svelte';
  import { blocks, follow, followLog, tail } from './follow.ts';
  import { MigrationConfirmation, ConflictError, ForbiddenError, tokenMessage, limitMessage, LimitError, active, client, commandText, parseCommand, type Access, type Project, type RunFile, type Actions, type Run, type Pipeline } from './api.ts';

  let {expired,reset}: {expired:boolean;reset:(expired:boolean)=>void} = $props();
  let password = $state('');
  let access = $state<Access>();
  let catalog = $state<Project[]>([]);
  const projects = $derived(catalog.filter(p=>!p.publish));
  const launchable = $derived(access?.role==='reader' ? [] : access?.role==='operator' ? projects : catalog);
  const canLaunch = $derived(access?.role==='admin' || launchable.length>0);
  let project = $state('');
  let focused = $state<{offset: number; text: string}>();
  let api = $state.raw<ReturnType<typeof client>>();
  let busy = $state(false);
  let error = $state('');
  let listError = $state('');
  let disconnected = $state('');
  let statusError = $state('');
  let pipelineError = $state('');
  let fileError = $state('');
  let actionError = $state('');
  let actions = $state<Actions>();
  let actionRevision = $state(0);
  let listReady = $state(false);
  let opening = $state<string>();
  let runs = $state<Run[]>([]);
  let older = $state<Run[]>([]);
  const denied=new Set<string>();
  const allowed=(r:Run)=>!denied.has(r.run_id);
  let expanded = false;
  let gaps = $state<string[]>([]);
  let more = $state(true);
  const recent = $derived(runs.slice(0,200));
  const visible = $derived.by(()=>{
    if (queue) return runs.filter(r=>active(r.status));
    const seen = new Set(recent.map(r=>r.run_id));
    const live = new Map(runs.map(r=>[r.run_id,r]));
    return [...recent,...older.filter(r=>!seen.has(r.run_id)).map(r=>live.get(r.run_id) ?? r)];
  });
  function bridge(anchor:string, batch:Run[]) {
    const {rows,complete}=fillGap(older,anchor,batch);
    older=rows;
    if (complete) gaps=gaps.filter(id=>id!==anchor);
  }
  function loadMore(anchor?:string) {
    void act(async ()=>{
      const last=anchor ? visible[visible.findIndex(r=>r.run_id===anchor)-1] : visible.at(-1);
      if (!last) return;
      // Start retaining displaced rows before awaiting the first history page.
      expanded=true;
      const batch=(await api!.list(last.run_id,lifetime.signal)).filter(allowed);
      if (anchor) return bridge(anchor,batch);
      older=[...older,...batch];
      more=batch.length===200;
    });
  }
  let selected = $state<Run>();
  let details = $state<Pipeline>();
  const snapshot = $derived(details?.plan);
  const job = $derived(selected?.name ? snapshot?.jobs?.[selected.name] : undefined);
  let artifacts = $state<RunFile[]>([]);
  let log = $state('');
  const lines=$derived(blocks(log));
  let loading = $state(false);
  let shortened = $state(false);
  let output = $state<HTMLPreElement>();
  let editing = $state(false);
  let page = $state<'Runs'|'Channels'|'Templates'|'Modules'>('Runs');
  let queue = $state(false);
  let notices = $state<{text:string;id:string}[]>([]);
  let inbox = $state(false);
  let unread = $state(0);
  function notify(text:string, id:string) {
    notices = [{text,id},...notices].slice(0,20);
    if (!inbox) unread = Math.min(20,unread+1);
  }
  let command = $state('');
  const lifetime = new AbortController();
  let selection = new AbortController();
  let logReads = new AbortController();
  let generation = 0;
  const pathRun = () => /^\/runs\/([0-9a-f-]{36})\/?$/i.exec(location.pathname)?.[1];
  const message = (e: unknown) => e instanceof Error ? e.message : String(e);

  function dispose() {
    generation++;
    selection.abort();
    logReads.abort();
    lifetime.abort();
  }
  onDestroy(dispose);

  function signOut(expired:boolean) {
    if (lifetime.signal.aborted) return;
    dispose();
    reset(expired);
    history.replaceState(null,'','/');
  }

  async function act(task: () => Promise<void>) {
    if (busy) return;
    busy = true;
    error = '';
    try { await task(); } catch (e) { error = message(e); }
    finally { busy = false; }
  }

  function signIn() {
    void act(async () => {
      const session = client(password.trim(),{
        signal:lifetime.signal,
        expired:()=>{ if (api===session) signOut(true); else password=''; },
      });
      access = await session.access();
      catalog = await session.projects();
      project = launchable[0]?.name ?? '';
      api = session;
      password = '';
      selectRun(pathRun());
      // A deep link can stream its log before the first list arrives.
      const {signal}=lifetime;
      follow(signal,async()=>{
        const list=(await session.list(undefined,signal)).filter(allowed);
        const delta=await reconcile(runs,older,list,session.status);
        const anchor=expanded && gapAnchor(runs,list);
        const batch=anchor ? await session.list(list[199].run_id,signal) : undefined;
        return {list,anchor,batch,...delta};
      },({list,updates,alerts,anchor,batch})=>{
        if (listReady) {
          for (const r of alerts.filter(allowed)) notify([r.project,r.name || 'Run',r.status].filter(Boolean).join(' · '), r.run_id);
        }
        older=mergeHistory(runs,older,list,updates,expanded);
        if (anchor && batch) {
          gaps=[anchor,...gaps];
          bridge(anchor,batch.filter(allowed));
        }
        runs=list.filter(allowed);
        listReady=true;
        listError='';
        if (!opening && !statusError && runs.length && page==='Runs') selectRun(runs[0].run_id);
        return 2000;
      },e=>{
        if (e instanceof ForbiddenError) {
          runs=[];
          older=[];
          notices=[];
          gaps=[];
          unread=0;
          listReady=true;
          clearSelection();
        }
        listError=message(e);
      });
    });
  }

  function clearSelection() {
    selection.abort();
    logReads.abort();
    generation++;
    opening=undefined;
    selected=undefined;
    log = '';
    focused = undefined;
    details = actions = undefined;
    artifacts = [];
    loading = true;
    shortened = false;
    error = disconnected = statusError = pipelineError = fileError = actionError = '';
  }

  function selectRun(id?: string) {
    page = 'Runs';
    inbox = false;
    clearSelection();
    if (!api || !id) return;
    opening=id;
    selection=new AbortController();
    logReads=new AbortController();
    selected = runs.find(r => r.run_id === id) ?? older.find(r => r.run_id === id);
    const session=api, {signal}=selection;
    let terminal=false;
    let pipelineRequested=false;
    follow(signal,()=>session.status(id),run=>{
      statusError='';
      selected=run;
      terminal=!active(run.status);
      const pipelineId=run.pipeline_id;
      if (pipelineId && !pipelineRequested) {
        pipelineRequested=true;
        follow(signal,()=>session.pipeline(pipelineId),p=>{
          pipelineError='';
          details=p;
          return active(p.status) ? 2000 : undefined;
        },e=>{
          if (e instanceof ForbiddenError) details=undefined;
          pipelineError=message(e);
        });
      }
      if (pipelineId && (run.status==='succeeded' || run.status==='failed')) {
        follow(signal,()=>session.artifacts(id),files=>{
          fileError='';
          artifacts=files.filter(f=>f.run_id===id && f.attempt_id===run.attempt_id);
          return undefined;
        },e=>{
          if (e instanceof ForbiddenError) artifacts=[];
          fileError=message(e);
        });
      }
      return terminal ? undefined : 1000;
    },e=>{
      if (e instanceof ForbiddenError) {
        denied.add(id);
        runs=runs.filter(allowed);
        older=older.filter(allowed);
        notices=notices.filter(n=>n.id!==id);
        unread=Math.min(unread,notices.length);
        clearSelection();
      }
      statusError=message(e);
    });
    const logs=logReads.signal;
    followLog(logs,()=>terminal,position=>session.logs(id,position,logs),async text=>{
      disconnected='';
      loading=false;
      if (!text) return;
      const stick=!log || !output || output.scrollHeight-output.clientHeight-output.scrollTop<32;
      const content=log+text;
      if (content.length>500000) shortened=true;
      log=tail(content);
      await tick();
      if (!signal.aborted && stick && output) output.scrollTop=output.scrollHeight;
    },logError);
    const position = new URLSearchParams(location.search).get('offset');
    if (position && /^\d+$/.test(position)) void focusLog(id, Number(position));
  }

  // Refresh server hints when an attempt or its siblings finish. Mutations
  // are always re-authorized, even if another user consumed the last retry.
  $effect(()=>{
    const session=api;
    const id=selected?.run_id;
    const status=selected?.status;
    const pipelineStatus=details?.status;
    // A module may be disabled between the last poll and POST /retry.
    void actionRevision;
    if (!session || !id || access?.role==='reader') return;
    const controller=new AbortController();
    const {signal}=controller;
    follow(signal,()=>session.actions(id,signal),info=>{
      actionError='';
      actions=info;
      return status && !active(status) && pipelineStatus && !active(pipelineStatus)
        && (info.retry || info.unavailable_pin) ? 10000 : undefined;
    },e=>{actions=undefined;actionError=message(e)});
    return ()=>controller.abort();
  });

  function logError(e:unknown) {
    if (e instanceof ForbiddenError) {
      logReads.abort();
      log='';
      focused=undefined;
      shortened=loading=false;
    }
    disconnected=message(e);
  }

  async function focusLog(id: string, position: number) {
    const epoch = generation;
    try {
      const chunk = await api!.logs(id, position,logReads.signal);
      if (epoch !== generation || logReads.signal.aborted) return;
      focused = {offset: position, text: chunk.text.split('\n').slice(0, 7).join('\n')};
      await tick();
      if (epoch===generation) document.getElementById('evidence')?.scrollIntoView({block:'center'});
    } catch (e) {
      if (epoch!==generation || logReads.signal.aborted) return;
      if (e instanceof ForbiddenError) logError(e);
      else error=message(e);
    }
  }

  function showEvidence(position: number) {
    if (!selected) return;
    history.pushState(null, '', '/runs/' + selected.run_id + '?offset=' + position);
    void focusLog(selected.run_id, position);
  }

  function navigate(id: string) {
    if (lifetime.signal.aborted) return;
    history.pushState(null, '', '/runs/' + id);
    selectRun(id);
  }

  function start() {
    void act(async () => {
      const result = await api!.start(parseCommand(command));
      editing = false;
      // Only list responses can advance the shared history cursor.
      navigate(result.run_id);
    });
  }

  function submitProject(request:()=>Promise<Pipeline | undefined>) {
    const epoch=generation;
    void act(async () => {
      try {
        const result = await request();
        if (!result || generation!==epoch) return;
        editing = false;
        navigate(result.runs[0].run_id);
      } catch(e) {
        if (epoch!==generation) return;
        if (e instanceof LimitError && actions && actions.retry && !editing) actions={...actions,limited:true,retry:false};
        if (e instanceof ConflictError && actions?.retry && !editing) {
          actions=undefined;
          actionRevision++;
        }
        throw e;
      }
    });
  }

  function buildProject() {
    const item=launchable.find(p=>p.name===project);
    if (!item || (item.publish && !confirm('Start '+item.name+'? This pipeline can publish externally.'))) return;
    const epoch = generation;
    submitProject(async () => {
      try {
        return await api!.build(item.name,item.publish);
      } catch (e) {
        if (!(e instanceof MigrationConfirmation)) throw e;
        if (generation !== epoch || !confirm(e.message+' Continue with '+item.name+'?')) return;
        return api!.build(item.name,item.publish,true);
      }
    });
  }

  function retry(id:string) {
    if (!actions?.retry) return;
    const publish=actions.publish;
    if (publish && !confirm('Retry pipeline '+id+'? Check the previous publication first. This can publish externally again.')) return;
    submitProject(()=>api!.retry(id,publish));
  }

  function cancel(id: string) {
    void act(async () => {
      const result = await api!.cancel(id);
      if (selected?.run_id === result.run_id) selected = result;
    });
  }
</script>

<svelte:window onpopstate={() => selectRun(pathRun() ?? runs[0]?.run_id)} />

<header>
  <div class="brand">
    <svg width="30" height="32" viewBox="0 0 30 32" fill="currentColor" aria-hidden="true">
      <path d="M1 7 15 0l14 7-6 3-8-4-8 4 22 11v4l-14 7-14-7 6-3 8 4 8-4L1 11Z"/>
      <path d="m1 14 10 5-6 3-4-2zm28 4-10-5 6-3 4 2z"/>
    </svg>
    Smelter
  </div>
  {#if api}
    <button class="plain" onclick={() => signOut(false)}>Sign out</button>
    {#if canLaunch}
    <button class="primary" onclick={() => { editing = !editing; error = ''; }}>
      {editing ? 'Close' : '+ New run'}
    </button>
    {/if}
  {/if}
</header>

{#if !api}
  <main class="login">
    <form onsubmit={e => { e.preventDefault(); signIn(); }}>
      <div class="eyebrow">Build server</div>
      <h1>Connect to Smelter</h1>
      <p>Use your server access token. It stays in memory until you refresh or close this tab.</p>
      <label for="token">Access token</label>
      <input id="token" autocomplete="off" type="password" required bind:value={password} />
      {#if error}<p role="alert">{error}</p>
      {:else if expired && !busy}<p role="alert">{tokenMessage}</p>{/if}
      <button class="primary" disabled={busy || !password.trim()}>{busy ? 'Connecting…' : 'Connect →'}</button>
    </form>
  </main>
{:else}
  <main>
    <div class="tabs">
      {#each ['Runs','Channels','Templates',...(access?.role==='admin'?['Modules']:[])] as name}
        <button aria-pressed={page===name} onclick={() => { page=name as typeof page; inbox=false; editing=false; }}>{name}</button>
      {/each}
      <small>{access?.role}</small>
      <button aria-expanded={inbox} onclick={() => {inbox=!inbox; unread=0;}}>Alerts{unread ? ' · '+unread : ''}</button>
    </div>
    {#if inbox}
      <div class="compose notices">
        <h2>Session alerts</h2>
        {#each notices as notice}
          <button class="plain" onclick={() => navigate(notice.id)}>{notice.text} · {notice.id.slice(0,8)} →</button>
        {:else}<p>Run results and channel changes will appear here.</p>{/each}
      </div>
    {/if}
    {#if editing}
      {#if launchable.length}
        <form class="compose" onsubmit={e => { e.preventDefault(); buildProject(); }}>
          <label for="project">Registered project</label>
          <div>
            <select id="project" bind:value={project}>
              {#each launchable as item}<option value={item.name}>{item.name}{item.publish?' · Publishes':''}</option>{/each}
            </select>
            <button disabled={busy} class="primary">Start pipeline</button>
          </div>
        </form>
      {/if}
      {#if access?.role === 'admin'}
      <form class="compose" onsubmit={e => { e.preventDefault(); start(); }}>
        <label for="command">Command and arguments as a JSON array</label>
        <div>
          <input id="command" required spellcheck="false" placeholder='["cmake", "--version"]' bind:value={command} />
          <button disabled={busy} class="primary">Queue run</button>
        </div>
      </form>
      {/if}
    {/if}
    {#if error}<p role="alert">{error}</p>{/if}

    {#if page==='Channels' && access}
      <Delivery {api} projects={catalog} {access} {navigate} {notify} />
    {:else if page==='Templates'}
      <Templates />
    {:else if page==='Modules' && access?.role==='admin'}
      <Modules {api} {navigate} />
    {:else}
    {#if listError}<p role="alert">Run list · {listError}</p>{/if}
    {#if statusError}<p role="alert">Run status · {statusError}</p>{/if}
    {#if actionError}<p role="alert">Actions · {actionError}</p>{/if}
    {#if queue || selected?.status==='queued'}
      <QueuePanel {api} run={selected?.status==='queued' ? selected : undefined} />
    {/if}
    <div class="workspace">
      <aside>
        <div class="summary">
          <h2>{queue ? 'Active runs' : 'Recent runs'}</h2>
          <button class="plain" onclick={() => queue=!queue}>{queue ? 'Show all' : 'Queue · '+runs.filter(r=>active(r.status)).length}</button>
        </div>
        <nav>
          {#each visible as run (run.run_id)}
            {#if !queue && gaps.includes(run.run_id)}
              <button disabled={busy} class="plain" onclick={()=>loadMore(run.run_id)}>Load intervening runs</button>
            {/if}
            <a href={'/runs/' + run.run_id} aria-current={selected?.run_id === run.run_id ? 'page' : undefined}
              onclick={e => {
                if (e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
                e.preventDefault();
                navigate(run.run_id);
              }}>
              <span class="summary"><span class="badge {run.status}">{run.status}</span><code>{run.run_id.slice(0, 8)}</code></span>
              {#if run.project}<strong class="run-project">{run.project}</strong>{/if}
              <span class="ellipsis" title={commandText(run) || run.name}>{run.name ?? commandText(run)}</span>
              {#if run.pipeline_id}<small>Pipeline {run.pipeline_id.slice(0, 8)}</small>{/if}
              <small>{new Date(run.created_at).toLocaleString()}</small>
            </a>
          {:else}
            <p>{!listReady ? 'Loading runs…' : queue ? 'Queue is empty' : 'No runs yet'}</p>
          {/each}
          {#if !queue && more && recent.length===200}
            <button disabled={busy} class="plain" onclick={()=>loadMore()}>Load earlier runs</button>
          {/if}
        </nav>
      </aside>

      {#if selected}
        <section>
          <div class="detail">
            {#if selected.project}<strong class="run-project" data-testid="run-project">Project {selected.project}</strong>{/if}
            <h1>{selected.name ?? 'Run'} <code>{selected.run_id.slice(0, 8)}</code></h1>
            <span class="badge {selected.status}">{selected.status}</span>
            {#if actions?.cancel && (selected.status === 'running' || selected.status === 'queued')}
              <button disabled={busy} class="danger" onclick={() => cancel(selected!.run_id)}>Cancel run</button>
            {/if}
          </div>
          {#if job?.step?.pin}
            <ModulePin pin={job.step.pin} recipe={job.step.recipe} />
          {:else if job?.step}
            <code class="command">Step · {job.step.extension} · Recipe {job.step.recipe}</code>
          {:else if selected.command.length}
            <code class="command">{commandText(selected)}</code>
          {/if}
          {#if job?.report?.pin}<ModulePin pin={job.report.pin} />{/if}
          <div class="meta">
            <span>{new Date(selected.created_at).toLocaleString()}</span>
            {#if selected.agent_id}<span title={selected.agent_id}>Agent {selected.agent_id.slice(0, 8)}</span>{/if}
            {#if selected.exit_code !== null}<strong>Exit code {selected.exit_code}</strong>{/if}
            {#if selected.reason}<span>{selected.reason}</span>{/if}
          </div>
          {#if selected.accelerator}
            <Acceleration spec={selected.accelerator} summary={selected.acceleration} status={selected.status}/>
          {/if}
          <details class="identifiers" data-testid="attempt-ids">
            <summary>{selected.attempt_id ? 'Attempt ' + selected.attempt_id.slice(0,8) : 'Not assigned'} · Run ID</summary>
            <code>Run {selected.run_id}</code>
            {#if selected.attempt_id}<code>Attempt {selected.attempt_id}</code>{/if}
          </details>
          {#if pipelineError}<p role="alert">Pipeline · {pipelineError}</p>{/if}
          {#if fileError}<p role="alert">Artifacts · {fileError}</p>{/if}
          {#if selected.pipeline_id && details && snapshot}
            {@const pipeline = selected.pipeline_id}
            <div class="pipeline">
              <div class="summary">
                <h2 title={pipeline}>Pipeline {pipeline.slice(0, 8)}</h2>
                {#if actions?.retry}
                  <button disabled={busy} onclick={()=>retry(pipeline)}>Retry pipeline{actions.publish?' · Publishes':''}</button>
                {/if}
                <code title={snapshot.config_hash}>Config {snapshot.config_hash.slice(0, 10)}</code>
              </div>
              {#if actions?.limited}<p role="status">{limitMessage}</p>{/if}
              {#if actions?.unavailable_pin}
                <div role="status">
                  Retry unavailable. Ask an administrator to restore or enable this exact module on the server.
                  <ModulePin pin={actions.unavailable_pin} />
                </div>
              {/if}
              <div class="siblings" data-testid="pipeline-runs">
                {#each attempts(details.runs) as {run:sibling, previous} (sibling.run_id)}
                  <button class="badge {sibling.status}" aria-current={sibling.run_id === selected.run_id ? 'step' : undefined}
                    data-run-id={sibling.run_id} data-attempt-id={sibling.attempt_id}
                    title={'Run ' + sibling.run_id + (sibling.attempt_id ? ' · Attempt ' + sibling.attempt_id : '')}
                    onclick={() => navigate(sibling.run_id)}>{sibling.name} · {sibling.status} · Run {sibling.run_id.slice(0,8)}{sibling.attempt_id ? ' · Attempt ' + sibling.attempt_id.slice(0,8) : ''}{previous ? ' · Previous' : ''}</button>
                {/each}
              </div>
              {#if snapshot.isolated}<p>Isolated execution · No network</p>{/if}
              {#each snapshot.sources as source}
                {#if source.pin}
                  <ModulePin pin={source.pin} revision={source.revision} tree={source.tree_sha256} />
                {:else}
                  <p>{source.path} · {source.kind} / {source.branch}
                    {#if source.shelf} · Shelf {source.shelf.id}@{source.shelf.version} · Base{/if}
                    {#if source.pr} · PR #{source.pr.number} · Head{/if}
                    · <code>{source.revision}</code>
                  </p>
                {/if}
                {#if source.pr}
                  <details>
                    <summary>Pull request snapshot</summary>
                    <p>Base <code>{source.pr.base}</code></p>
                    <p>Tree <code>{source.pr.tree}</code></p>
                  </details>
                {/if}
              {/each}
              {#if snapshot.engine}
                {@const engine = snapshot.engine}
                <details>
                  <summary>Engine · {engine.path}</summary>
                  <button onclick={() => navigate(engine.run_id)}>Producer {engine.run_id.slice(0, 8)}</button>
                  <code>SHA-256 {engine.sha256}</code>
                </details>
              {/if}
            </div>
          {/if}
          {#if selected.status === 'succeeded' && selected.attempt_id && selected.name && snapshot?.jobs?.[selected.name]?.report}
            {#key selected.run_id + selected.attempt_id}
              <ExtensionReport {api} id={selected.run_id} attempt={selected.attempt_id} />
            {/key}
          {/if}
          {#each artifacts as artifact (artifact.run_id+'/'+artifact.path)}
            <ArtifactFile {api} file={artifact} />
          {/each}
          {#if focused}
            <div class="terminal" id="evidence">
              <div class="summary">
                <h2>Log excerpt · byte {focused.offset}</h2>
                <button class="plain" onclick={() => navigate(selected!.run_id)}>Close</button>
              </div>
              <pre>{#each blocks(focused.text) as block}<span>{block}</span>{/each}</pre>
            </div>
          {/if}
          {#if access && !active(selected.status)}
            {#key selected.run_id}
              {#if artifacts.some(a => a.path === 'game.jsonl')}
                <GameReport {api} id={selected.run_id} {navigate} />
              {/if}
              <Diagnostics {api} {access} {projects} id={selected.run_id} {navigate} {showEvidence} />
            {/key}
          {/if}
          <div class="terminal">
            <div class="summary">
              <h2>Console output</h2>
              {#if active(selected.status) && !disconnected}<span class="live">● Live</span>{/if}
            </div>
            {#if disconnected}<p role="alert">Log · {disconnected}</p>{/if}
            {#if shortened}<small>Showing the latest output. Use smelter logs for the complete log.</small>{/if}
            <pre bind:this={output}>{#if !log}{loading ? 'Loading…' : active(selected.status) ? 'Waiting for output…' : 'No output'}{:else}{#each lines as block}<span>{block}</span>{/each}{/if}</pre>
          </div>
        </section>
      {:else}
        <section class="empty">
          {#if opening || !listReady}
            <h1>{opening ? 'Opening run…' : 'Loading runs…'}</h1>
          {:else if runs.length}
            <h1>Choose a run</h1>
          {:else if canLaunch}
            <h1>Queue your first build</h1><p>Choose New run to get started.</p>
          {:else}
            <h1>No runs yet</h1>
            <p>{access?.role==='reader' ? 'Waiting for the first run.' : 'Ask the administrator to register a project available to your role.'}</p>
          {/if}
        </section>
      {/if}
    </div>
    {/if}
  </main>
{/if}
<style>
  .identifiers {margin:8px 0; color:var(--muted); font-size:.86rem}
  .identifiers summary {cursor:pointer}
  .identifiers code {display:block; overflow-wrap:anywhere; user-select:all}
  .siblings button {max-width:100%; overflow-wrap:anywhere; text-align:left}
  pre span:not(:only-child) {display:block}
  .tabs {display:flex; align-items:center; gap:5px; margin:-10px 0 25px; border-bottom:1px solid var(--line)}
  .tabs small {margin-left:auto; text-transform:capitalize}
  .tabs button {background:transparent; color:var(--muted); border:0; border-radius:0; padding-block:14px}
  .tabs button[aria-pressed=true], .tabs button[aria-expanded=true] {color:var(--accent);box-shadow:inset 0 -2px var(--accent)}
  .notices button {display:block; text-align:left}
  @media(max-width:520px){.tabs small{display:none}.tabs button{padding-inline:6px}.tabs button:last-child{margin-left:auto}}
</style>
