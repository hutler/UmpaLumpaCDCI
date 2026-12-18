<script lang="ts">
  import { onMount } from 'svelte';
  import { client, type Access, type Project, type Report, type Preview } from './api.ts';
  let { api, access, projects, id, navigate, showEvidence }: {
    api: ReturnType<typeof client>; access: Access; projects: Project[]; id: string;
    navigate: (id: string) => void; showEvidence: (offset: number) => void;
  } = $props();
  let facts = $state<Report>();
  let question = $state('');
  let busy = $state(false);
  let error = $state('');
  let preview = $state<Preview>();
  let confirmed = $state(false);
  let remaining = $state<number>();
  let messages = $state<{question: string; answer: string}[]>([]);
  let result = $state('');
  let expanded = $state(false);
  const writable = $derived(access.role === 'admin' && projects.some(p => p.name === facts?.project));
  const describe = (e: unknown) => e instanceof Error ? e.message : String(e);
  onMount(() => {
    api.report(id).then(r => facts = r).catch(e => error = describe(e));
  });

  async function ask(yaml = false) {
    if (busy || !question.trim() || preview) return;
    busy = true;
    result = error = '';
    try {
      const reply = await api.ask(id, question, yaml);
      messages.push({question, answer: reply.hypothesis});
      remaining = reply.remaining_requests;
      question = '';
      confirmed = false;
      preview = reply.preview;
    } catch (e) { error = describe(e); }
    finally { busy = false; }
  }
  async function apply() {
    if (!confirmed || !preview || !facts?.project || busy) return;
    busy = true;
    error = '';
    try {
      const saved = await api.apply(facts.project, preview);
      preview = undefined;
      confirmed = false;
      result = 'Updated ' + facts.project + ' · SHA-256 ' + saved.sha256 + '. No build was started.';
    } catch (e) { error = describe(e); }
    finally { busy = false; }
  }
</script>

<div class="diagnostics">
  {#if facts}
    {@const m = facts.metrics}
    <div class="summary">
      <h2>Build diagnostics{facts.project ? ' · ' + facts.project : ''}</h2>
      {#if facts.baseline_run_id}
        {@const baseline = facts.baseline_run_id}
        <button class="plain" onclick={() => navigate(baseline)}>Last green · {baseline.slice(0,8)} ↗</button>
      {/if}
    </div>
    <div class="totals">
      <span class:bad={m.error_count > 0}>{m.error_count} errors</span>
      <span>{m.warning_count} warnings</span>
      {#if m.duration_ms !== null}<span>{(m.duration_ms/1000).toFixed(2)} s</span>{/if}
      {#if m.tests_passed + m.tests_failed + m.tests_skipped > 0}
        <span class:bad={m.tests_failed > 0}>{m.tests_passed} passed · {m.tests_failed} failed · {m.tests_skipped} skipped</span>
      {/if}
    </div>
    {#if facts.truncated || facts.baseline_truncated}<p>Large log. The diagnostic comparison is partial.</p>{/if}
    {#if facts.log_missing}<p>Log unavailable for this attempt.</p>{/if}
    {#each facts.errors.slice(0, expanded ? undefined : 5) as issue}
      <div class="finding" class:warning={issue.severity === 'warning'}>
        <div class="labels">
          <strong>{issue.code ?? issue.tool} · {issue.severity}</strong>
          {#if issue.file}<code>{issue.file}{issue.line ? ':'+issue.line : ''}{issue.column ? ':'+issue.column : ''}</code>{/if}
          {#if issue.is_new}<small>New</small>{/if}
          {#if issue.count > 1}<small>×{issue.count}</small>{/if}
          <a href={issue.web_url} onclick={e => {
            if (e.ctrlKey || e.metaKey || e.shiftKey) return;
            e.preventDefault(); showEvidence(issue.offset);
          }}>Log line {issue.log_line} ↗</a>
        </div>
        {issue.message}
      </div>
    {/each}
    {#if facts.errors.length > 5}
      <button class="plain" onclick={() => expanded = !expanded}>{expanded ? 'Show less' : 'All findings (' + facts.errors.length + ')'}</button>
    {/if}
    {#if facts.changes.length}
      <details>
        <summary>Source changes ({facts.changes.length})</summary>
        {#each facts.changes as c}
          <p>{c.kind} · {c.path} · <code>{c.from || '—'} → {c.to || '—'}</code></p>
        {/each}
      </details>
    {/if}
    {#if facts.tests.length}
      <details>
        <summary>Test results ({facts.tests.length})</summary>
        {#each facts.tests as t}
          <p>{t.status} · {t.name} · <a href={t.web_url} onclick={e => {e.preventDefault();showEvidence(t.offset)}}>Line {t.log_line}</a></p>
        {/each}
      </details>
    {/if}
    {#if access.ai && access.role !== 'reader'}
      <details class="chat">
        <summary>Ask about this build</summary>
        <p>Each question uses this run’s diagnostic summary. Check suggestions against the log. Keep code and secrets out of questions.</p>
        {#each messages as m}
          <div class="exchange"><strong>{m.question}</strong><small>AI suggestion</small><div>{m.answer}</div></div>
        {/each}
        {#if preview}
          <div class="review">
            <strong>Replace all jobs in {facts.project}</strong>
            <p>Review every command. This replaces the project file and can remove comments and formatting.</p>
            <div class="compare">
              <div><small>Current file</small><pre>{preview.before}</pre></div>
              <div><small>Proposed file</small><pre>{preview.after}</pre></div>
            </div>
            <label><input type="checkbox" bind:checked={confirmed} /> I reviewed the full file and trust these commands.</label>
            <div class="actions">
              <button disabled={busy} onclick={() => {preview=undefined;confirmed=false;result='Discarded. File unchanged.'}}>Discard</button>
              <button class="primary" disabled={!confirmed || busy} onclick={apply}>Apply YAML</button>
            </div>
          </div>
        {:else}
          <form onsubmit={e => { e.preventDefault(); void ask(); }}>
            <input aria-label="Build question" placeholder="How can I verify a fix?" maxlength="512" bind:value={question} disabled={busy || remaining === 0}/>
            <div class="actions">
              {#if remaining !== undefined}<small>{remaining} requests remaining</small>{/if}
              {#if writable}
                <button type="button" disabled={busy || remaining === 0 || !question.trim()} onclick={() => ask(true)}>Preview YAML</button>
              {/if}
              <button class="primary" disabled={busy || remaining === 0 || !question.trim()}>{busy ? 'Waiting…' : 'Ask'}</button>
            </div>
          </form>
        {/if}
        {#if result}<p role="status">{result}</p>{/if}
      </details>
    {:else if !access.ai}
      <small>Local diagnostics · AI off</small>
    {/if}
  {/if}
  {#if error}<p role="alert">{error}</p>{/if}
</div>

<style>
  .diagnostics {margin-top:20px; overflow-wrap:anywhere; font-size:.91rem}
  .summary, .totals, .labels, .actions {display:flex; align-items:center; flex-wrap:wrap; gap:6px 16px}
  .totals {color:var(--muted); margin:7px 0 12px}
  .bad {color:#ffaaaa}
  .finding {border-left:3px solid #e57980; padding:10px 14px; background:var(--panel); margin-bottom:6px}
  .warning {border-color:#e4bb6a}
  .labels {margin-bottom:5px}
  .labels strong {text-transform:uppercase; font-size:.76rem; letter-spacing:.03em}
  .labels a {margin-left:auto}
  a, summary {color:var(--accent);cursor:pointer}
  details {margin:10px 0}
  details p {margin:9px 0}
  .chat, .exchange {padding:14px 16px; border:1px solid var(--line);border-radius:8px}
  .chat {background:var(--panel)}
  .exchange {background:#0e1219; margin:12px 0; white-space:pre-wrap}
  .exchange small {display:block; color:var(--accent); margin:10px 0 3px}
  .actions {justify-content:flex-end; margin-top:10px}
  .actions small {margin-right:auto}
  .review {margin-top:14px}
  .compare {display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:10px;margin-bottom:12px}
  pre {height:auto;max-height:350px;white-space:pre; margin:6px 0}
  input[type=checkbox] {width:auto}
  @media(max-width:850px){.compare {grid-template-columns:minmax(0,1fr)}}
</style>
