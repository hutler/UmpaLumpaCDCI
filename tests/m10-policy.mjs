import assert from 'node:assert/strict';
import {capabilities,createAuthority,localPolicy,matrix} from '../scripts/m10-authority.mjs';

const installation='alpha',project_id='tide',local_project='Tide',local_id='artist',subject='one';
const member={project_id,local_project,rights:['runs.read'],channels:[]};
const account={local_id,subject,memberships:[member]};
const policy=localPolicy([account]);
assert.throws(()=>localPolicy([account,{...account,local_id:'duplicate'}]));
assert.throws(()=>localPolicy([account,{local_id:'other',subject:'two',memberships:[{...member,project_id:'alias'}]}]));
const row={local_id,principal_id:subject,project_id,local_project,operation:'runs.read',
  object_type:'project',object_id:local_project,request_id:'req',version:1};
assert.ok(policy.accepts(row));
for(const [field,value] of Object.entries({principal_id:'other',local_id:'other',project_id:local_project,
  local_project:project_id,operation:'logs.read',object_type:'channel',object_id:project_id}))
  assert.equal(policy.accepts({...row,[field]:value}),false);
const state={installation,mode:'managed',sequence:1,generation:1,assignments:[row]};
for(const change of [{installation:'beta'},{capability_version:2},{operation_matrix:{...matrix,worker:[]}},
  {generation:2},{sequence:2},{extension:'old'}])
  await assert.rejects(capabilities(async q=>({...q,capability_version:1,contract_version:1,operation_matrix:matrix,...change}),state));
const claims={sub:subject,sid:'session',exp:Date.now()/1000+60};
const client={state:()=>structuredClone(state),check:async()=>true};
const rp={finish:async()=>({claims,accessToken:'private'}),userinfo:async()=>({sub:subject}),verifyLogout:async()=>claims};
const authority=createAuthority({installation,client,rp,policy,ready:()=>true});
state.installation='other';
await assert.rejects(authority.finish());
state.installation=installation;
const first=await authority.finish();
row.version++;
await assert.rejects(first.projects());
await authority.backchannel('synthetic');
assert.equal(first.active(),false);
const second=await authority.finish();
claims.exp=Date.now()/1000-1;
authority.expire();
assert.equal(second.active(),false);
await assert.rejects(authority.finish());
// Simulate a coalesced pull with an old cursor, then a post-revocation
// acknowledgement. Neither the old session nor a failed pull can authorize.
claims.exp=Date.now()/1000+60;
const stale=Promise.withResolvers(),started=Promise.withResolvers();
let revoked=false,ack=false,pulls=0,offline=false;
const live=createAuthority({installation,client,policy,ready:()=>!revoked || ack,
  rp:{...rp,revoke:async()=>{revoked=true;ack=false;}},
  async sync(){
    assert.ok(revoked);
    if(++pulls===1){started.resolve();return stale.promise;}
    if(offline) throw Error('offline');
    ack=true;
  }});
const previous=await live.finish();
const closing=previous.logout();
assert.equal(previous.active(),false);
await started.promise;
await assert.rejects(live.finish());
stale.resolve();
await closing;
assert.ok(ack && pulls===2);
const next=await live.finish();
offline=true;
await assert.rejects(next.logout(),/offline/);
assert.equal(next.active(),false);
await assert.rejects(live.finish());
console.log('M10 local ACL, capability mismatch, expiry, logout and assignment version OK');
