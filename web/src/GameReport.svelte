<script lang="ts">
  import {onMount} from 'svelte';
  import {type GameReport, type client} from './api.ts';
  const {api,id,navigate}: {api:ReturnType<typeof client>; id:string; navigate:(id:string)=>void} = $props();
  let report = $state<GameReport>();
  let error = $state('');
  let current = $state('');
  let previous = $state('');
  let split = $state(50);
  const bytes = (n:number) => n.toLocaleString() + ' B';
  const percent = (n:number) => (n * 100).toLocaleString(undefined,{maximumFractionDigits:4}) + '%';
  const time = (n:number) => Number(n.toPrecision(4)) + ' ms';

  onMount(() => {
    let disposed = false;
    const urls:string[] = [];
    async function load() {
      const data = await api.game(id);
      if (disposed) return;
      report = data;
      if (!data.screenshot) return;
      const frame = await api.screenshot(id, data.screenshot);
      if (disposed) return;
      current = URL.createObjectURL(frame);
      urls.push(current);
      if (data.baseline?.screenshot && data.visual) {
        const base = await api.screenshot(data.baseline.run_id, data.baseline.screenshot);
        if (disposed) return;
        split = Math.round(100 * (data.visual.focus_x ?? 0.5));
        previous = URL.createObjectURL(base);
        urls.push(previous);
      }
    }
    load().catch(e => { if (!disposed) error = String(e); });
    return () => { disposed = true; urls.forEach(url=>URL.revokeObjectURL(url)); };
  });
</script>

<section class="game" aria-label="Game report">
  {#if report}
    {@const r = report}
    {@const perf = r.performance}
    <div class="summary">
      <h2>{r.scene.scene} · {r.build.engine}</h2>
      <span class="badge" class:failed={r.verdict === 'failed'} class:succeeded={r.verdict === 'passed'}>{r.verdict}</span>
    </div>
    <p>{r.scene.camera} · {r.scene.settings} · {r.scene.time_ms} ms · Seed {r.scene.seed}</p>
    {#each r.violations as problem}<strong class="problem">{problem}</strong>{/each}
    <div class="stats">
      <div><small>Game · {r.result.status}</small>
        <b>{r.junit.passed} passed · {r.junit.failed} failed</b>
        <small>JUnit · {r.junit.skipped} skipped</small>
      </div>
      <div><small>Package</small><b>{bytes(r.build.size)}</b>
        {#if r.result.max_bytes !== null}<small>Limit {bytes(r.result.max_bytes)}</small>{/if}
      </div>
      <div><small>Median frame</small><b>{perf.median_ms === null ? '—' : time(perf.median_ms)}</b>
        {#if perf.delta_ms !== null}<small>Δ {perf.delta_ms > 0 ? '+' : ''}{time(perf.delta_ms)}</small>{/if}
        {#if r.result.max_frame_ms !== null}<small>Limit {time(r.result.max_frame_ms)}</small>{/if}
      </div>
      <div><small>Changed pixels</small><b>{r.visual ? percent(r.visual.diff) : '—'}</b>
        {#if r.visual}<small>{r.visual.changed_pixels.toLocaleString()} of {r.visual.total_pixels.toLocaleString()}</small>{/if}
        {#if r.result.max_diff !== null}<small>Limit {percent(r.result.max_diff)}</small>{/if}
      </div>
    </div>
    {#if r.baseline}
      {@const base = r.baseline}
      <div class="reference">
        <button class="plain" onclick={()=>navigate(base.run_id)}>Baseline {base.run_id.slice(0,8)} ↗</button>
        <code title={base.sha256}>{base.sha256.slice(0,12)}</code>
        <small>{bytes(base.size)}{base.median_ms !== null ? ' · ' + time(base.median_ms) : ''}</small>
      </div>
    {/if}
    {#if r.comparison_reason}<p>Comparison · {r.comparison_reason}</p>{/if}
    {#if current}
      <div class="frames">
        <img src={current} alt="Current frame" />
        {#if previous}
          <img class="before" src={previous} alt="Baseline frame" style:clip-path={'inset(0 '+(100-split)+'% 0 0)'} />
          <div class="divider" style:left={split+'%'}></div>
          <span class="left">Baseline</span>
        {/if}
        <span class="right">Current</span>
      </div>
      {#if previous}
        <input aria-label="Compare baseline and current frames" type="range" min="0" max="100" bind:value={split} />
      {/if}
    {/if}
    {#if r.junit.failures.length}
      {#each r.junit.failures as failure}<p>{failure}</p>{/each}
    {/if}
    {#if r.dump}<p>Crash dump · {bytes(r.dump.size)} · <code>smelter download {id} crash.dmp --out crash.dmp</code></p>{/if}
    <details>
      <summary>Package and test environment</summary>
      <p>{r.build.package} · SHA-256 <code>{r.build.sha256}</code></p>
      <p>Attempt <code>{r.attempt_id}</code></p>
      <p>{r.build.compiler} · {r.build.sdk} · {r.build.os}</p>
      <p>{r.build.cpu} · {r.build.gpu} · Driver {r.build.driver}</p>
      <p>{perf.warmup} warmup frames · {perf.samples} samples</p>
    </details>
  {:else if !error}
    <p>Loading game report…</p>
  {/if}
  {#if error}<p role="alert">{error}</p>{/if}
</section>
<style>
  .game {margin-top:16px; padding:16px; border:1px solid var(--line); background:var(--panel); border-radius:12px; overflow-wrap:anywhere}
  .summary,.reference {display:flex; align-items:center; gap:10px; flex-wrap:wrap}
  .summary {justify-content:space-between}
  .reference button {padding:3px 8px; color:var(--accent)}
  .stats {display:grid; grid-template-columns:repeat(auto-fit,minmax(min(145px,100%),1fr)); gap:12px; margin:14px 0}
  .stats div {border-left:2px solid #48505c; padding-left:10px}
  .problem,small,b {display:block}
  .problem {color:#ffaaaa; margin-top:6px}
  .frames {max-width:900px; margin:14px auto 0; position:relative; border-radius:6px; overflow:hidden}
  img {display:block; width:100%}
  .before,.divider {position:absolute; inset:0}
  .divider {width:2px; background:white; box-shadow:0 0 4px #0009}
  .left,.right {position:absolute; top:8px; padding:3px 8px; background:#101318db; border-radius:4px; font-size:.8rem}
  .left {left:8px}
  .right {right:8px}
  input {display:block; max-width:900px; margin:4px auto; padding:4px 0; accent-color:var(--accent); cursor:ew-resize}
  details {margin-top:10px}
  summary {cursor:pointer}
  p {margin-top:5px}
</style>
