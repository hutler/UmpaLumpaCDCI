<script lang="ts">
  import { tick, onDestroy } from 'svelte';
  import Diagnostics from './Diagnostics.svelte';
  import GameReport from './GameReport.svelte';
  import Delivery from './Delivery.svelte';
  import QueuePanel from './QueuePanel.svelte';
  import Templates from './Templates.svelte';
  import { attempts, mergeHistory, reconcile } from './history.ts';
  import { active, client, commandText, parseCommand, type Access, type Project, type Artifact, type Run, type Pipeline } from './api.ts';

  let password = $state('');
  let access = $state<Access>();
  let catalog = $state<Project[]>([]);
  const projects = $derived(catalog.filter(p=>!p.publish));
  let project = $state('');
  let focused = $state<{offset: number; text: string}>();
  let api = $state<ReturnType<typeof client>>();
  let busy = $state(false);
  let error = $state('');
  let disconnected = $state('');
  let runs = $state<Run[]>([]);
  let older = $state<Run[]>([]);
  let more = $state(true);
  const recent = $derived(runs.slice(0,200));
  const visible = $derived.by(()=>{
    if (queue) return runs.filter(r=>active(r.status));
    const seen = new Set(recent.map(r=>r.run_id));
    const live = new Map(runs.map(r=>[r.run_id,r]));
    return [...recent,...older.filter(r=>!seen.has(r.run_id)).map(r=>live.get(r.run_id) ?? r)];
  });
  function loadMore() {
    void act(async ()=>{
      const last=visible.at(-1);
      if (!last) return;
      const batch=await api!.list(last.run_id);
      older=[...older,...batch];
      more=batch.length===200;
    });
  }
  let selected = $state<Run>();
  let details = $state<Pipeline>();
  let nextDetailsAt = 0;
  const snapshot = $derived(details?.plan);
  let artifacts = $state<Artifact[]>([]);
  let log = $state('');
  let loading = $state(false);
  let shortened = $state(false);
  let output = $state<HTMLPreElement>();
  let editing = $state(false);
  let page = $state<'Runs'|'Channels'|'Templates'>('Runs');
  let queue = $state(false);
  let notices = $state<{text:string;id:string}[]>([]);
  let inbox = $state(false);
  let unread = $state(0);
  function notify(text:string, id:string) {
    notices = [{text,id},...notices].slice(0,20);
    if (!inbox) unread = Math.min(20,unread+1);
  }
  let command = $state('');
  let timer: ReturnType<typeof setTimeout>;
  let generation = 0;
  let offset = 0;
  let done = false;
  const pathRun = () => /^\/runs\/([0-9a-f-]{36})\/?$/i.exec(location.pathname)?.[1];
  const message = (e: unknown) => e instanceof Error ? e.message : String(e);

  async function act(task: () => Promise<void>) {
    if (busy) return;
    busy = true;
    error = '';
    try { await task(); } catch (e) { error = message(e); }
    finally { busy = false; }
  }

  function signIn() {
    void act(async () => {
      const session = client(password.trim());
      access = await session.access();
      catalog = await session.projects();
      project = projects[0]?.name ?? '';
      runs = await session.list();
      api = session;
      password = '';
      selectRun(pathRun() ?? runs[0]?.run_id);
    });
  }

  function selectRun(id?: string) {
    page = 'Runs';
    inbox = false;
    clearTimeout(timer);
    generation++;
    log = '';
    focused = undefined;
    details = undefined;
    artifacts = [];
    loading = true;
    shortened = done = false;
    offset = 0;
    selected = runs.find(r => r.run_id === id) ?? older.find(r => r.run_id === id);
    error = disconnected = '';
    if (api) void poll(generation, id);
    const position = new URLSearchParams(location.search).get('offset');
    if (position && /^\d+$/.test(position) && id) void focusLog(id, Number(position));
  }

  async function focusLog(id: string, position: number) {
    const epoch = generation;
    try {
      const chunk = await api!.logs(id, position);
      if (epoch !== generation) return;
      focused = {offset: position, text: chunk.text.split('\n').slice(0, 7).join('\n')};
      await tick();
      document.getElementById('evidence')?.scrollIntoView({block:'center'});
    } catch (e) { if (epoch === generation) error = message(e); }
  }

  function showEvidence(position: number) {
    if (!selected) return;
    history.pushState(null, '', '/runs/' + selected.run_id + '?offset=' + position);
    void focusLog(selected.run_id, position);
  }

  function navigate(id: string) {
    history.pushState(null, '', '/runs/' + id);
    selectRun(id);
  }

  async function poll(epoch: number, id?: string) {
    if (!api || generation !== epoch) return;
    let delay = 2000;
    try {
      const list = await api.list();
      if (generation !== epoch) return;
      const {updates, alerts} = await reconcile(runs, older, list, api.status);
      if (generation !== epoch) return;
      for (const r of alerts) notify((r.name || 'Run') + ' · ' + r.status, r.run_id);
      older = mergeHistory(runs, older, list, updates);
      runs = list;
      if (!id && runs.length) id = runs[0].run_id;
      if (id && !done) {
        const run = updates.get(id) ?? await api.status(id);
        const chunk = await api.logs(id, offset);
        if (generation !== epoch) return;
        const stick = !offset || !output || output.scrollHeight - output.clientHeight - output.scrollTop < 32;
        selected = run;
        loading = false;
        offset = chunk.next;
        if (chunk.text) {
          const content = log + chunk.text;
          if (content.length > 500000) shortened = true;
          log = content.slice(-500000);
          await tick();
          if (generation !== epoch) return;
          if (stick && output) output.scrollTop = output.scrollHeight;
        }
        if (run.pipeline_id && ['succeeded','failed'].includes(run.status) && chunk.eof) {
          const files = await api.artifacts(id);
          if (generation !== epoch) return;
          artifacts = files;
        }
        done = chunk.eof && !active(run.status);
        if (!done) delay = chunk.eof ? 150 : 0;
      }
      // Other jobs can finish or retry after the selected run has ended.
      if (selected?.pipeline_id && (!details ||
          (details.runs.some(r=>active(r.status)) && Date.now() >= nextDetailsAt))) {
        const result = await api.pipeline(selected.pipeline_id);
        if (generation !== epoch) return;
        details = result;
        nextDetailsAt = Date.now() + 2000;
      }
      disconnected = '';
    } catch (e) {
      if (generation === epoch) disconnected = message(e);
    }
    if (generation === epoch) timer = setTimeout(() => poll(epoch, id), delay);
  }

  function start() {
    void act(async () => {
      const result = await api!.start(parseCommand(command));
      editing = false;
      runs = [result, ...runs.filter(r => r.run_id !== result.run_id)];
      navigate(result.run_id);
    });
  }

  function buildProject() {
    void act(async () => {
      const result = await api!.build(project);
      editing = false;
      runs = [...result.runs, ...runs.filter(r => !result.runs.some(s => s.run_id === r.run_id))];
      navigate(result.runs[0].run_id);
    });
  }

  function cancel(id: string) {
    void act(async () => {
      const result = await api!.cancel(id);
      if (selected?.run_id === result.run_id) selected = result;
    });
  }

  onDestroy(() => {
    generation++;
    clearTimeout(timer);
  });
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
    <button class="plain" onclick={() => location.reload()}>Sign out</button>
    {#if access?.role === 'admin' || (access?.role !== 'reader' && projects.length)}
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
      {#if error}<p role="alert">{error}</p>{/if}
      <button class="primary" disabled={busy || !password.trim()}>{busy ? 'Connecting…' : 'Connect →'}</button>
    </form>
  </main>
{:else}
  <main>
    <div class="tabs">
      {#each ['Runs','Channels','Templates'] as name}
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
      {#if projects.length}
        <form class="compose" onsubmit={e => { e.preventDefault(); buildProject(); }}>
          <label for="project">Registered project</label>
          <div>
            <select id="project" bind:value={project}>
              {#each projects as item}<option value={item.name}>{item.name}</option>{/each}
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
    {#if disconnected}<p role="alert">{disconnected} Retrying…</p>{/if}
    {#if page==='Channels' && access}
      <Delivery {api} projects={catalog} {access} {navigate} {notify} />
    {:else if page==='Templates'}
      <Templates />
    {:else}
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
            <a href={'/runs/' + run.run_id} aria-current={selected?.run_id === run.run_id ? 'page' : undefined}
              onclick={e => {
                if (e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
                e.preventDefault();
                navigate(run.run_id);
              }}>
              <span class="summary"><span class="badge {run.status}">{run.status}</span><code>{run.run_id.slice(0, 8)}</code></span>
              <span class="ellipsis" title={commandText(run)}>{run.name ?? commandText(run)}</span>
              {#if run.pipeline_id}<small>Pipeline {run.pipeline_id.slice(0, 8)}</small>{/if}
              <small>{new Date(run.created_at).toLocaleString()}</small>
            </a>
          {:else}
            <p>{queue ? 'Queue is empty' : 'No runs yet'}</p>
          {/each}
          {#if !queue && more && recent.length===200}
            <button disabled={busy} class="plain" onclick={loadMore}>Load earlier runs</button>
          {/if}
        </nav>
      </aside>

      {#if selected}
        <section>
          <div class="detail">
            <h1>{selected.name ?? 'Run'} <code>{selected.run_id.slice(0, 8)}</code></h1>
            <span class="badge {selected.status}">{selected.status}</span>
            {#if access?.role !== 'reader' && (selected.status === 'running' || selected.status === 'queued')}
              <button disabled={busy} class="danger" onclick={() => cancel(selected!.run_id)}>Cancel run</button>
            {/if}
          </div>
          <code class="command">{commandText(selected)}</code>
          <div class="meta">
            <span>{new Date(selected.created_at).toLocaleString()}</span>
            {#if selected.agent_id}<span title={selected.agent_id}>Agent {selected.agent_id.slice(0, 8)}</span>{/if}
            {#if selected.exit_code !== null}<strong>Exit code {selected.exit_code}</strong>{/if}
            {#if selected.reason}<span>{selected.reason}</span>{/if}
          </div>
          {#if selected.pipeline_id && details && snapshot}
            {@const pipeline = selected.pipeline_id}
            <div class="pipeline">
              <div class="summary">
                <h2 title={pipeline}>Pipeline {pipeline.slice(0, 8)}</h2>
                <code title={snapshot.config_hash}>Config {snapshot.config_hash.slice(0, 10)}</code>
              </div>
              <div class="siblings" data-testid="pipeline-runs">
                {#each attempts(details.runs) as {run:sibling, previous} (sibling.run_id)}
                  <button class="badge {sibling.status}" aria-current={sibling.run_id === selected.run_id ? 'step' : undefined}
                    data-run-id={sibling.run_id} data-attempt-id={sibling.attempt_id}
                    title={'Run ' + sibling.run_id + (sibling.attempt_id ? ' · Attempt ' + sibling.attempt_id : '')}
                    onclick={() => navigate(sibling.run_id)}>{sibling.name} · {sibling.status} · {sibling.run_id.slice(0,8)}{previous ? ' · Previous' : ''}</button>
                {/each}
              </div>
              {#if snapshot.isolated}<p>Isolated execution · No network</p>{/if}
              {#each snapshot.sources as source}
                <p>{source.path} · {source.kind} / {source.branch}
                  {#if source.shelf} · Shelf {source.shelf.id}@{source.shelf.version} · Base{/if}
                  {#if source.pr} · PR #{source.pr.number} · Head{/if}
                  · <code>{source.revision}</code>
                </p>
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
              {#each artifacts as artifact}
                <details>
                  <summary>{artifact.path} · {artifact.size.toLocaleString()} bytes</summary>
                  <code>SHA-256 {artifact.sha256}</code>
                </details>
              {/each}
            </div>
          {/if}
          {#if focused}
            <div class="terminal" id="evidence">
              <div class="summary">
                <h2>Log excerpt · byte {focused.offset}</h2>
                <button class="plain" onclick={() => navigate(selected!.run_id)}>Close</button>
              </div>
              <pre>{focused.text}</pre>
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
            {#if shortened}<small>Showing the latest output. Use smelter logs for the complete log.</small>{/if}
            <pre bind:this={output}>{loading ? 'Loading…' : log || (active(selected.status) ? 'Waiting for output…' : 'No output')}</pre>
          </div>
        </section>
      {:else}
        <section class="empty">
          <h1>{runs.length ? 'Opening run…' : 'Queue your first build'}</h1>
          {#if !runs.length}<p>{access?.role==='reader' ? 'Waiting for the first run.' : 'Choose New run or run a command from the CLI.'}</p>{/if}
        </section>
      {/if}
    </div>
    {/if}
  </main>
{/if}
<style>
  .tabs {display:flex; align-items:center; gap:5px; margin:-10px 0 25px; border-bottom:1px solid var(--line)}
  .tabs small {margin-left:auto; text-transform:capitalize}
  .tabs button {background:transparent; color:var(--muted); border:0; border-radius:0; padding-block:14px}
  .tabs button[aria-pressed=true], .tabs button[aria-expanded=true] {color:var(--accent);box-shadow:inset 0 -2px var(--accent)}
  .notices button {display:block; text-align:left}
  @media(max-width:520px){.tabs small{display:none}.tabs button{padding-inline:6px}.tabs button:last-child{margin-left:auto}}
</style>
