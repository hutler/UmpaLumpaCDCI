<script lang="ts">
  import {type client,type Deployments,type Delivery,type TargetState} from './api.ts';
  import {poll} from './poll.ts';

  let {api,project,publisher,head,disabled,navigate}:{
    navigate:(id:string)=>void;
    api:ReturnType<typeof client>;project:string;publisher:boolean;head:Delivery|undefined;disabled:boolean;
  }=$props();
  let snapshot=$state<Deployments>();
  let selected=$state<string[]>([]);
  let pending=$state<{revision:string;targets:TargetState[]}>();
  let busy=$state(false);
  let error=$state('');
  let offline=$state(false);
  let monitor:ReturnType<typeof poll>;
  const aligned=$derived(!!head && snapshot?.assignment===head.id && snapshot?.sha256===head.sha256);
  const available=(s:TargetState)=>['idle','failed','expired'].includes(s.status) &&
    (head?.action!=='rollback'||s.target.rollback);
  const chosen=$derived(snapshot?.targets.filter(s=>selected.includes(s.target.id)&&available(s))??[]);
  const stale=$derived(!!pending && (pending.revision!==snapshot?.revision || !aligned ||
    pending.targets.some(item=>!chosen.some(row=>row.target.id===item.target.id&&row.operation===item.operation))));
  $effect(()=>{
    const name=project;
    monitor=poll(5000, signal=>api.deployments(name,signal), data=>{
      if(snapshot && snapshot.revision!==data.revision) selected=[];
      snapshot=data;
      offline=false;
    },()=>offline=true);
    return monitor.stop;
  });
  async function approve(){
    if(!pending||!head||stale||busy||disabled||offline)return;
    busy=true;
    error='';
    try{
      await api.approve(project,head,pending.revision,pending.targets.map(s=>s.target.id));
      selected=[];
    }catch(e){error=e instanceof Error?e.message:String(e)}
    finally{pending=undefined;await monitor.refresh();busy=false}
  }
</script>

{#if snapshot?.targets.length}
  <section class="destinations" aria-label="Deployment targets">
    <h2>Deployment targets</h2>
    {#if !head}<p>Assign a verified build to QA first.</p>
    {:else if !aligned}<p role="alert">QA changed. Waiting for the current assignment.</p>{/if}
    {#each snapshot.targets as s (s.target.id)}
      <div class="destination">
        <label>
          {#if publisher}
            <input type="checkbox" value={s.target.id} bind:group={selected}
              disabled={disabled||offline||!aligned||!!pending||busy||!available(s)} />
          {/if}
          <b>{s.target.label}</b>
          <small>{s.target.destination}</small>
        </label>
        <span>
          {s.status==='idle'&&head?.action==='rollback'&&!s.target.rollback?'Rollback unavailable':s.status}
          {s.remote_id??''}
        </span>
        {#if s.run_id && s.attempt_id}
          <button class="plain" title={s.attempt_id} onclick={()=>navigate(s.run_id!)}>Attempt {s.attempt_id.slice(0,8)} →</button>
        {/if}
        {#if s.status==='pending'}<small>In progress or awaiting reconciliation · {s.assignment}</small>{/if}
      </div>
    {/each}
    {#if publisher && aligned && head}
      {#if pending}
        <h3>{head.action==='rollback'?'Restore':'Deploy'} · {project} / QA</h3>
        <p>{head.package} · Run {head.run_id.slice(0,8)}</p>
        <code>SHA-256 {head.sha256}</code>
        <ul>{#each pending.targets as s}<li>{s.target.label} · {s.target.destination}</li>{/each}</ul>
        <p>Each selected target runs independently. This authorizes the publisher to send the package.</p>
        {#if stale}<p role="alert">Targets changed. Cancel and review again.</p>{/if}
        <button class="primary" disabled={busy||disabled||offline||stale} onclick={approve}>Confirm deployment</button>
        <button disabled={busy} onclick={()=>pending=undefined}>Cancel</button>
      {:else}
        <button disabled={busy||disabled||offline||!chosen.length} onclick={()=>{
          if(snapshot){pending={revision:snapshot.revision,targets:chosen};error=''}
        }}>Review deployment</button>
      {/if}
    {/if}
    {#if error}<p role="alert">{error}</p>{/if}
  </section>
{/if}
{#if offline}<p role="alert">Deployment targets unavailable. Approval disabled.</p>{/if}

<style>
  .destinations{border:1px solid #343943;border-radius:10px;padding:1.15rem;margin:1.2rem 0;background:#171b20}
  .destination{display:flex;align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap;border-top:1px solid #343943;padding:12px 0}
  label{display:flex;align-items:center;gap:12px;flex-wrap:wrap}
  input{width:18px;height:18px;accent-color:#ff9e56}
  span{color:#ffb880;overflow-wrap:anywhere}
  small{color:#b4bdc9}
  code{overflow-wrap:anywhere}
  button{margin-top:8px}
</style>
