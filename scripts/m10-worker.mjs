// Trusted operator process. Do not mount this controller, the signer or the
// stdio host on the public router. Machine proofs use PSina's Ed25519 domain.
import {randomUUID,verify,createPublicKey} from 'node:crypto';
import {isDeepStrictEqual as same} from 'node:util';
import {requireAccess as check, extension} from './m10-authority.mjs';

const natural=n=>Number.isSafeInteger(n) && n>0;
const uuid=s=>typeof s==='string' && /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(s);
const positiveTTL=n=>natural(n) && n<=5000;
const clock=()=>({wall:Date.now(),mono:performance.now()});
function remaining(start,ttl) {
  check(positiveTTL(ttl));
  const wall=Date.now()-start.wall, mono=performance.now()-start.mono;
  check(wall>=0 && mono>=0);
  const left=Math.floor(ttl-Math.max(wall,mono));
  check(left>0);
  return left;
}

export async function createWorkerController({call,send,origin,installation,projectId,localProject,
    listen='127.0.0.1:0',ready,onError=()=>{}}) {
  check(typeof ready==='function' && typeof send==='function' && typeof origin==='function');
  const workers=new Map();
  let stopped=false, flushing;
  function active(w) {
    check(!stopped && ready() && (!w || workers.get(w.executor_id)===w));
  }
  active();
  const {address}=await call({op:'worker-listen',installation,capability:extension,listen});
  async function enroll({executor_id,version,public_key,isolation,claim,submit,owner_id,
      kind,project_id,local_project,operations,capabilities={}}) {
    active();
    check(kind==='worker' && project_id===projectId && local_project===localProject &&
      Array.isArray(operations) && same([...operations].sort(),['worker.claim','worker.submit']));
    check(!workers.has(executor_id) && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,95}$/.test(executor_id) &&
      natural(version) && /^[a-f0-9]{64}$/.test(public_key) && ['trusted','isolated'].includes(isolation) &&
      typeof owner_id==='string' && owner_id && [claim,submit].every(g=>uuid(g?.grant_id) && natural(g.generation)) &&
      claim.grant_id!==submit.grant_id);
    const w={executor_id,version,public_key,isolation,owner_id,
      claim:structuredClone(claim),submit:structuredClone(submit)};
    workers.set(executor_id,w);
    try {
      const session=await call({op:'worker-register',installation,executor_id,version,isolation,capabilities,
        project_id:projectId,local_project:localProject});
      w.agent_id=session.agent_id;
      active(w);
      const grant=g=>({grant_id:g.grant_id,generation:g.generation});
      return {...session,scope:{installation,project_id:projectId,object_id:localProject,executor_id,version,
        public_key,isolation,claim:grant(claim),submit:grant(submit)}};
    } catch (error) {
      if(workers.get(executor_id)===w) await revoke(executor_id);
      throw error;
    }
  }
  async function revoke(executor_id) {
    const w=workers.get(executor_id);
    workers.delete(executor_id);
    if(w?.agent_id) await call({op:'worker-revoke',installation,agent_id:w.agent_id});
  }
  async function decision(w,a,name,action) {
    const {executor_id,version,public_key,isolation}=w;
    const {grant_id,generation}=w[name];
    const request_id=a.requests[name];
    const payload={installation,executor_id,version,grant_id,generation,request_id,action,
      project_id:projectId,object_type:'project',object_id:localProject,
      operation:'worker.'+name,params:{isolation}};
    active(w);
    const raw=JSON.stringify({...payload,public_key});
    const result=await call({op:'worker-sign',installation,agent_id:w.agent_id,lease_id:a.id,payload:raw});
    const signature=Buffer.from(result.signature);
    const key=createPublicKey({format:'jwk',key:{kty:'OKP',crv:'Ed25519',
      x:Buffer.from(public_key,'hex').toString('base64url')}});
    check(verify(null,Buffer.concat([Buffer.from('PSina/machine/v1\0'),Buffer.from(raw)]),key,signature));
    const proof={payload:Buffer.from(raw).toString('base64url'),signature:signature.toString('base64url')};
    active(w);
    const start=clock();
    const r=await send({action:'machine',proof});
    check(r?.ok===true && r.kind==='worker' && r.generation===generation &&
      typeof r.owner_id==='string' && r.owner_id && uuid(r.job_id) && uuid(r.decision_id) &&
      same(r.payload,{...payload,public_key}));
    const d={request_id,decision_id:r.decision_id,grant_id,generation};
    if(action==='reserve') a.reserved.push(d);
    if(!a.pair.job_id) {
      a.pair.job_id=r.job_id;
      a.owner=r.owner_id;
    }
    check(r.job_id===a.pair.job_id && a.owner===r.owner_id && w.owner_id===r.owner_id);
    if(action==='reserve') a.pair[name]=d;
    else check(same(a.pair[name],d));
    remaining(start,r.ttl_ms);
    return {start,ttl:r.ttl_ms};
  }
  async function refresh(w) {
    active(w);
    const {agent_id,executor_id,version}=w;
    const offer=await call({op:'worker-peek',installation,agent_id});
    if(!offer) {w.lease=null;return;}
    const {lease_id,pipeline_id,run_id}=offer;
    const first=w.lease?.id!==lease_id;
    if(first) w.lease={id:lease_id,pair:{},reserved:[],requests:{claim:randomUUID(),submit:randomUUID()}};
    const a=w.lease;
    if(!first && remaining(a.start,a.ttl)>a.ttl/2) return;
    let sent=false;
    try {
      const begin=clock();
      const o=await origin(pipeline_id);
      check(o?.allowed===true);
      remaining(begin,o.ttl_ms);
      if(first) {
        const one=await decision(w,a,'claim','reserve');
        const two=await decision(w,a,'submit','reserve');
        check(a.pair.claim.decision_id!==a.pair.submit.decision_id);
        for(const v of [one,two]) remaining(v.start,v.ttl);
      }
      const claim=await decision(w,a,'claim','continue');
      const submit=await decision(w,a,'submit','continue');
      active(w);
      if(!first) remaining(a.start,a.ttl);
      a.start=clock();
      a.ttl=Math.min(remaining(begin,o.ttl_ms),remaining(claim.start,claim.ttl),remaining(submit.start,submit.ttl));
      sent=true;
      await call({op:'worker-allow',installation,agent_id,executor_id,version,lease_id,pipeline_id,run_id,
        deadline:a.start.wall+a.ttl,pair:a.pair});
    } catch (err) {
      // A completion can arrive while a renewal is in flight. Its closed
      // lease cannot be renewed or reused. A later offer needs its own pair.
      if(!first && workers.get(executor_id)===w) {
        const current=await call({op:'worker-peek',installation,agent_id});
        if(current?.lease_id!==lease_id) {w.lease=null;return;}
      }
      // Only before the first local commit is absence of effects certain.
      if(first && !sent) for(const {request_id,decision_id} of a.reserved)
        await send({action:'machine-result',request_id,decision_id,receipt_id:decision_id,
          outcome:'cancelled'}).catch(()=>{});
      throw err;
    }
  }
  async function tick(w) {
    try {await refresh(w);}
    catch {
      if(workers.get(w.executor_id)===w) {
        await revoke(w.executor_id).catch(()=>{});
        onError({executor_id:w.executor_id,code:'denied'});
      }
    } finally {w.busy=false;}
  }
  async function report() {
    active();
    for(const receipt of await call({op:'worker-receipts',installation})) {
      active();
      const result=await send(receipt);
      check(result?.ok===true && typeof result.late==='boolean');
      await call({op:'worker-ack',installation,...receipt});
    }
  }
  function flush() {return flushing??=report().finally(()=>{flushing=null;});}
  const timer=setInterval(()=>{
    for(const w of workers.values()) if(w.agent_id && !w.busy) w.busy=tick(w);
  },125);
  const reports=setInterval(()=>flush().catch(()=>onError({code:'receipt-pending'})),1000);
  return {address,enroll,revoke,flush,async close(){
    if(stopped) return;
    stopped=true;
    clearInterval(timer); clearInterval(reports);
    workers.clear();
    await call({op:'worker-stop',installation});
  }};
}
