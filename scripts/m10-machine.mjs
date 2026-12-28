import {isDeepStrictEqual as same} from 'node:util';
import {requireAccess as check,matrix} from './m10-authority.mjs';

// The local registration pins the public key, owner and scope. No executor key
// travels to the browser. PSina verifies the signature on each continuation.
export async function reserve({site,registration,proof,continuation,operation,params}) {
  const {installation}=site;
  const {executor_id,owner_id,public_key,version,kind,project_id,local_project}=registration;
  check(matrix[kind]?.includes(operation) && registration.operations.includes(operation));
  const input=structuredClone(proof),next=structuredClone(continuation);
  const p=JSON.parse(Buffer.from(input.payload,'base64url'));
  const {grant_id,request_id,generation}=p;
  const channel=operation==='channel.package';
  const expected={installation,executor_id,public_key,version,project_id,operation,params,
    object_type:channel?'channel':'project',object_id:channel?registration.channel:local_project,
    grant_id,request_id,generation,action:'reserve'};
  check(same(p,expected) && same(JSON.parse(Buffer.from(next.payload,'base64url')),{...p,action:'continue'}));
  async function ask(proof,payload) {
    const start=Date.now();
    const d=await site.send({action:'machine',proof});
    check(d.ok===true && same(d.payload,payload) && d.kind===kind && d.owner_id===owner_id &&
      d.generation===generation && d.job_id && d.decision_id && Number.isSafeInteger(d.ttl_ms) &&
      d.ttl_ms>0 && d.ttl_ms<=5000 && Date.now()>=start && Date.now()<start+d.ttl_ms);
    return {...d,deadline:start+d.ttl_ms};
  }
  const decision=await ask(input,p);
  const {decision_id,job_id}=decision;
  async function renew() {
    const current=await ask(next,{...p,action:'continue'});
    check(current.decision_id===decision_id && current.job_id===job_id);
    return current.deadline;
  }
  return {renew,fields:{installation,actor:executor_id,kind,project:local_project,decision_id,request_id},
    grant_id,generation,job_id,project_id};
}

export async function report({site,call,request_id,decision_id}) {
  const base={installation:site.installation,request_id};
  const {message,ack}=await call({...base,op:'m10-receipt'});
  check(message.decision_id===decision_id && message.request_id===request_id);
  if(!ack) {
    check((await site.send(message)).ok===true);
    await call({...base,op:'m10-ack-result',message});
  }
  return message;
}

// A lost response never calls reserve or start again. Accept an MFA operator's
// original status result only for the grant and receipt stored by this host.
export async function reconcile({site,call,request_id,status,confirmed}) {
  check(confirmed===true && status.ok===true);
  const {message,grant_id}=await call({op:'m10-receipt',installation:site.installation,request_id});
  const found=status.decisions.filter(d=>d.request_id===request_id);
  check(grant_id && grant_id===status.grant_id && found.length===1 && found[0].decision_id===message.decision_id &&
    (found[0].outcome==='unknown' || (found[0].outcome===message.outcome && found[0].receipt_id===message.receipt_id)));
  return report({site,call,request_id,decision_id:message.decision_id});
}

export async function machine(input) {
  const {site,call,registration}=input;
  const {operation,params}=JSON.parse(Buffer.from(input.proof.payload,'base64url'));
  const op=new Map([['runs.read','runs'],['channel.package','package'],['build.start','start']]).get(operation);
  check(op && params && Object.getPrototypeOf(params)===Object.prototype);
  if(op==='start') check(same(params,{}));
  if(op==='runs') check(same(Object.keys(params).sort(),['limit','offset']));
  if(op==='package') check(same(Object.keys(params).sort(),['attempt','channel','event','offset','run','sha256']) &&
    params.channel===registration.channel);
  const {renew,fields,grant_id,project_id,generation}=await reserve({...input,operation,params});
  const origin=op==='start'?{origin:{grant_id,project_id,generation}}:{};
  const deadline=await renew();
  const result=await call({...params,...fields,...origin,op,deadline});
  const {request_id,decision_id}=fields;
  if(op==='start') await report({site,call,request_id,decision_id});
  else check((await site.send({action:'machine-result',request_id,decision_id,receipt_id:decision_id,outcome:'completed'})).ok);
  check(Date.now()<deadline && site.ready());
  return result;
}
