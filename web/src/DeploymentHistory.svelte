<script lang="ts">
  import type {client,HistoryPage,HistoryFilter} from './api.ts';
  import {command,reasons} from './deploy.ts';

  let {api,project,navigate,publisher}:{
    api:ReturnType<typeof client>;project:string;navigate:(id:string)=>void;publisher:boolean;
  }=$props();
  let open=$state(false);
  let page=$state<HistoryPage>();
  let error=$state('');
  let cursors=$state<number[]>([]);
  let draft=$state<HistoryFilter>({target:'',assignment:'',operation:''});
  let filters=$state<HistoryFilter>({target:'',assignment:'',operation:''});
  let refresh=$state(0);
  function apply(){
    filters={...draft};
    cursors=[];
    refresh++;
  }
  $effect(()=>{
    if(!open)return;
    const controller=new AbortController();
    const signal=controller.signal;
    const before=cursors.at(-1);
    void refresh;
    page=undefined;
    error='';
    api.deploymentHistory(project,filters,before,signal)
      .then(data=>{if(!signal.aborted)page=data})
      .catch(e=>{if(!signal.aborted)error=e.message});
    return ()=>controller.abort();
  });
</script>

<details bind:open>
  <summary>Deployment history</summary>
  {#if open}
    <form onsubmit={e=>{e.preventDefault();apply()}}>
      <label>Target ID<input bind:value={draft.target} placeholder="All targets" /></label>
      <label>QA assignment<input bind:value={draft.assignment} placeholder="Any assignment" /></label>
      <label>Operation<input bind:value={draft.operation} placeholder="Any operation" /></label>
      <button>Apply</button>
      <button type="button" onclick={()=>{draft={target:'',assignment:'',operation:''};apply()}}>Reset</button>
    </form>
    {#if error}<p role="alert">{error}</p>
    {:else if !page}<p role="status">Loading history…</p>
    {:else}
      <div class="controls">
        <button disabled={!cursors.length} onclick={()=>cursors.pop()}>Newer events</button>
        <button disabled={!page.next} onclick={()=>{if(page?.next)cursors.push(page.next)}}>Older events</button>
        <button class="plain" onclick={()=>refresh++}>Refresh</button>
      </div>
      {#each page.items as event (event.seq)}
        <article>
          <div class="controls">
            <strong>{event.target}</strong>
            <b>{event.status} {event.phase??''} {event.remote_id??''}</b>
            <small>{new Date(event.created_at).toLocaleString()} · {event.actor}</small>
            <button class="plain" title={event.attempt_id} onclick={()=>navigate(event.run_id)}>Attempt {event.attempt_id.slice(0,8)} →</button>
          </div>
          {#if event.reason}<p>{reasons[event.reason]??event.reason}</p>{/if}
          {#if event.extension}
            {@const pin = event.extension.identity}
            <code>{pin.id} v{pin.version} · SHA-256 {pin.sha256}</code>
          {/if}
          <code>SHA-256 {event.sha256}</code>
          <code>QA {event.assignment}</code>
          <code>Operation {event.operation}</code>
          {#if publisher && ['uploaded','restored','reconciled'].includes(event.status)}
            <code>{command(project,event.target,event.assignment,event.operation,event.status)}</code>
          {/if}
        </article>
      {:else}<p>No matching deployment events.</p>{/each}
    {/if}
  {/if}
</details>
<style>
  details{margin:0 0 24px;border:1px solid var(--line);border-radius:10px;padding:14px;background:var(--panel)}
  summary{cursor:pointer;font-weight:600}
  form,.controls{display:flex;gap:12px;align-items:center;flex-wrap:wrap}
  form{align-items:flex-end;margin:16px 0}
  label{display:grid;gap:5px;flex:1;min-width:min(165px,100%);font-size:.87rem}
  input{min-width:0;width:100%}
  article{border-top:1px solid var(--line);margin-top:12px;padding-top:12px;overflow-wrap:anywhere}
  b{color:var(--accent)}
  code{display:block;color:var(--muted);font-size:.84rem;margin-top:5px;overflow-wrap:anywhere}
</style>
