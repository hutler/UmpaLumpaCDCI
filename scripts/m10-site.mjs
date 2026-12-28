import {existsSync,readFileSync,writeFileSync,renameSync} from 'node:fs';
import {isAbsolute,join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {randomUUID} from 'node:crypto';
import {isDeepStrictEqual as same} from 'node:util';
import {capabilities,createAuthority,extensionTransport,localPolicy,requireAccess as check} from './m10-authority.mjs';
import {inspectM10,syncM10} from './m10-mode.mjs';

// PSina's pinned operator SDK is installed separately. Do not fetch code at runtime.
export async function connectSite(config,host) {
  const {installation,psina,accounts,file,issuer,clientId,redirectUri,origin}=config;
  check(isAbsolute(psina) && isAbsolute(file));
  const load=path=>import(pathToFileURL(join(psina,path)));
  const [{Adapter,createTransport},{createClient},{bridge}]=await Promise.all([
    load('examples/adapter/client.mjs'),load('examples/oidc/client.mjs'),load('adapters/smelter/bridge.mjs')]);
  const tls={installation,origin,ca:readFileSync(config.ca),key:readFileSync(config.key),cert:readFileSync(config.cert)};
  const send=createTransport(tls),post=extensionTransport(tls);
  const binding={installation,issuer,clientId,origin,redirectUri};
  const pin=file+'.binding';
  if(existsSync(pin)) check(same(JSON.parse(readFileSync(pin,'utf8')),binding));
  else check(!existsSync(file));
  const rp=await createClient({issuer,clientId,redirectUri,ca:tls.ca,clientSecret:readFileSync(config.secret,'utf8').trim()});
  if(!existsSync(pin)) writeFileSync(pin,JSON.stringify(binding),{flag:'wx',mode:0o600});
  return manageSite({host,installation,accounts,file,Adapter,bridge,rp,send,post});
}

export function manageSite({host,installation,accounts,file,Adapter,bridge,rp,send,post}) {
  const policy=localPolicy(accounts);
  const {call}=host;
  const receipt=file+'.inventory';
  let verified,active,recovery,closed=false;
  const checkRecovery=Symbol();
  const client=new Adapter({file,installation,users:policy.users,
    accepts:policy.accepts,authorize:policy.authorize,verifyRecovery:v=>v===checkRecovery,
    async post(body) {
      if(body.action==='ack') {
        verified=null;
        await apply(client.state(),false);
      }
      return send(body);
    }});
  function ready() {
    if(!verified || closed || verified.until<=performance.now()) return false;
    const s=client.state();
    return s.mode==='managed' && !s.pendingAck && !s.reconcile &&
      verified.generation===s.generation && verified.sequence===s.sequence;
  }
  const authority=createAuthority({call,installation,client,rp,bridge,post,policy,ready,sync});
  async function apply(state,acknowledged) {
    const {mode,pilot,generation,sequence,inventory_id}=state;
    check(!state.reconcile && state.installation===installation);
    const capability=await capabilities(post,state);
    if(!inventory_id) {check(mode==='standalone');return;}
    const current=await inspectM10(host,installation);
    const sameInventory=current.inventory_id===inventory_id;
    if(!acknowledged && sameInventory && current.phase==='applied') {
      check(current.mode===mode && same(current.pilot,pilot));
      return;
    }
    const proof={installation,mode,pilot,generation,sequence,inventory_id,capability,
      last_ack:acknowledged?sequence:sequence-1,owner_confirmed:true,local_confirmed:true};
    if(current.phase==='recovery') {
      check(recovery && recovery.recovery_id===current.recovery_id && recovery.report_hash===current.report_hash &&
        recovery.inventory_id===inventory_id && mode===current.mode && same(pilot,current.pilot));
      Object.assign(proof,recovery);
    } else if(!sameInventory || current.phase==='prepared') {
      const local=JSON.parse(readFileSync(receipt,'utf8'));
      check(local.installation===installation && local.inventory_id===inventory_id &&
        local.mode===mode && same(local.pilot,pilot));
      const {report_hash,captured_at,recovery_id}=local;
      Object.assign(proof,{report_hash,captured_at,recovery_id});
    }
    const result=await syncM10(host,proof);
    if(acknowledged) check(result.ready && result.mode===mode && result.sequence===sequence);
  }
  async function refresh() {
    try {
      check(!closed);
      // Confirming an assignment can itself advance the issuer stream.
      // Never compare the pre-ack position with the resulting authority.
      await client.sync();
      const state=await client.sync();
      check(!state.reconcile && !state.pendingAck);
      await apply(state,true);
      verified={sequence:state.sequence,generation:state.generation,until:performance.now()+5000};
      authority.expire();
      return {installation,mode:state.mode,generation:state.generation,sequence:state.sequence,ready:ready()};
    } catch (error) {
      verified=null;
      authority.clear();
      throw error;
    }
  }
  function sync() {
    active??=refresh().finally(()=>{active=null;});
    return active;
  }
  async function inventory({mode,pilot=[],report_hash,recovery_verified}) {
    await sync();
    const local=await inspectM10(host,installation);
    check(recovery_verified===true && local.report_hash===report_hash && ['standalone','pilot','managed'].includes(mode)
      && (mode==='pilot')===(pilot.length>0) && pilot.every(id=>policy.users.includes(id)));
    const captured_at=Date.now();
    const {inventory_id}=await client.inventory(checkRecovery);
    const temp=receipt+'.'+randomUUID();
    writeFileSync(temp,JSON.stringify({installation,inventory_id,captured_at,mode,pilot:[...pilot].sort(),
      report_hash,recovery_id:local.recovery_id}),{mode:0o600,flag:'wx'});
    renameSync(temp,receipt);
    return {installation,inventory_id,mode,pilot};
  }
  // Trusted local console. Never accept these inputs on the public router.
  async function link({action,id,local_id,subject,challenge,receipt_id,confirmed}) {
    const person=policy.people.get(subject);
    check(confirmed===true && person && person.local_id===local_id);
    if(action==='prove') {
      check(challenge && (await send({action,id,challenge,local_id,method:'interactive'})).ok===true);
    } else {
      check(action==='activate' && receipt_id);
      const reply=await send({action,id,local_id,receipt_id});
      check(reply.ok===true && reply.id===id && reply.link_id && reply.local_id===local_id && reply.receipt_id===receipt_id);
      check((await call({op:'link',installation,local_id,subject,project:person.memberships[0].local_project})).ok);
    }
    return {ok:true};
  }
  async function recover({recovery_id,report_hash,inventory_id,revoked,rotated,reconciled,confirmed}) {
    check(!active && revoked===true && rotated===true && reconciled===true && confirmed===true);
    const current=await inspectM10(host,installation);
    check(current.phase==='recovery' && current.recovery_id===recovery_id && report_hash===current.report_hash);
    recovery={recovery_id,inventory_id,report_hash,recovery_verified:true,captured_at:Date.now()};
    try {
      check(inventory_id);
      const state=await sync();
      const restored=await inspectM10(host,installation);
      check(restored.phase==='applied' && restored.ready && restored.inventory_id===inventory_id);
      return state;
    } finally {recovery=null;}
  }
  return {installation,authority,ready,sync,inventory,link,recover,
    inspect:()=>inspectM10(host,installation),
    async send(body){check(ready());return send(body);},
    async close(){closed=true;authority.clear();await active?.catch(()=>{});client.close();}};
}
