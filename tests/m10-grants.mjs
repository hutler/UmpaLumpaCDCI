import assert from 'node:assert/strict';
import {createHash,generateKeyPairSync,randomUUID} from 'node:crypto';
import {join} from 'node:path';
import {mkdtempSync,readdirSync} from 'node:fs';
import {runManagedWorker} from './m10-worker-helper.mjs';
import {machine,reconcile} from '../scripts/m10-machine.mjs';
import {openPublisher} from '../scripts/m10-publisher.mjs';

export const machineTargets=['worker.claim','worker.submit','delivery.send'].map(operation=>({
  operation,object_type:'project',object_id:'tide'}));

export async function grants({site,call,owner,signerFromKey,session,epoch,binary,data,root,head,pipeline_id,tide}) {
  const installation=site.installation,project_id='tide',local_project='tide';
  async function cmd(action,fields) {
    const response=await owner.client.post('machine',{action,...fields});
    assert.equal(response.status,200,action+' '+(fields.kind??''));
    return response.body;
  }
  async function issue(kind,operations,params) {
    const {privateKey}=generateKeyPairSync('ed25519');
    const {sign,public_key}=signerFromKey(privateKey);
    const {executor_id,version,challenge}=await cmd('register',{kind,owner:owner.id,public_key});
    const ref={executor_id,version};
    const proof=sign({...ref,challenge,installation,action:'prove-key'});
    assert.equal((await site.send({action:'machine',proof})).ok,true);
    const target=operation=>({installation,project_id,object_type:'project',object_id:local_project,operation,params});
    const targets=operations.map(op=>({...target(op),seconds:900,max_uses:1}));
    const {grants}=await cmd('issue',{...ref,confirm:true,idempotency_key:randomUUID(),targets});
    const request_id=randomUUID();
    const {grant_id,generation}=grants[0];
    const registration={...ref,kind,public_key,project_id,local_project,operations,owner_id:owner.id};
    const signed=action=>sign({...target(operations[0]),...ref,grant_id,generation,request_id,action});
    return {grants,registration,privateKey:privateKey.export({format:'der',type:'pkcs8'}),request_id,
      proof:signed('reserve'),continuation:signed('continue'),status:()=>cmd('status',{grant_id}),
      revoke:()=>cmd('revoke',{grant_id,generation})};
  }

  const worker=await issue('worker',['worker.claim','worker.submit'],{isolation:'trusted'});
  const [claim,submit]=worker.grants;
  const built=await runManagedWorker({site,call,registration:worker.registration,privateKey:worker.privateKey,
    claim,submit,session,epoch,binary,data,tide});
  assert.equal(built.receipts.length,2);
  console.log('worker.claim + worker.submit confirmed');
  if(tide) {
    const {pipeline,run,attempt,sha256}=built;
    await session.run(epoch,'publish',{channel:'qa',run,attempt,sha256,expected_id:head.event,
      confirm:true,request_id:randomUUID()});
    head=await session.run(epoch,'head',{channel:'qa'});
    assert.deepEqual([head.run,head.attempt,head.sha256],[run,attempt,sha256]);
    pipeline_id=pipeline;
    const hash=createHash('sha256');
    let offset=0;
    while(offset<head.size) {
      const {hex}=await session.run(epoch,'package',{channel:'qa',event:head.event,run,attempt,sha256,offset});
      const bytes=Buffer.from(hex,'hex');
      assert.ok(bytes.length>0);
      hash.update(bytes);
      offset+=bytes.length;
    }
    assert.equal(hash.digest('hex'),sha256);
  }

  const service=await issue('service',['build.start'],{});
  const result=await machine({...service,site,call});
  assert.ok((await site.authority.origin(result.pipeline)).allowed);
  const status=await service.status();
  assert.equal(status.decisions[0].receipt_id,result.pipeline);
  await reconcile({site,call,request_id:service.request_id,status,confirmed:true});
  await service.revoke();
  await assert.rejects(site.authority.origin(result.pipeline));
  console.log('service origin confirmed and revoked');
  const interrupted=await issue('service',['build.start'],{});
  const before=await session.run(epoch,'runs',{offset:0,limit:10});
  const outage={...site,send:body=>{
    if(body.action==='machine-result') throw Error('ack offline');
    return site.send(body);
  }};
  await assert.rejects(machine({...interrupted,site:outage,call}),/ack offline/);
  const unknown=await interrupted.status();
  assert.equal(unknown.decisions[0].outcome,'unknown');
  const args={site,call,request_id:interrupted.request_id,confirmed:true};
  await assert.rejects(reconcile({...args,status}));
  const confirmed=await reconcile({...args,status:unknown});
  assert.equal((await interrupted.status()).decisions[0].receipt_id,confirmed.receipt_id);
  const after=await session.run(epoch,'runs',{offset:0,limit:10});
  assert.equal(after.total,before.total+1);
  console.log('service unknown resolved by original grant and receipt without requeue');

  const file=join(root,'local-publisher.db'),directory=mkdtempSync(join(root,'receiver-'));
  let publisher=openPublisher({file,site,call});
  try {
    const configure=()=>publisher.configure({project:local_project,target:'qa-sink',directory,confirmed:true});
    const old=configure();
    const target=configure();
    assert.notEqual(old.revision,target.revision);
    const params={...target,pipeline_id,run_id:head.run,attempt_id:head.attempt,assignment_id:head.event,
      channel:'qa',path:head.path,size:head.size,sha256:head.sha256};
    async function delivery() {
      const pub=await issue('publisher',['delivery.send'],params);
      const approval={installation,project_id,local_project,request_id:pub.request_id,params,
        confirmed:true,executor_id:pub.registration.executor_id};
      return {...pub,approval};
    }
    const first=await delivery();
    await assert.rejects(publisher.deliver({...first,approval:{...first.approval,params:{...params,...old}}}));
    await assert.rejects(publisher.deliver({...first,afterWrite:()=>{throw Error('lost receipt');}}),/lost receipt/);
    publisher.close();
    publisher=openPublisher({file,site,call});
    const second=await delivery();
    await assert.rejects(publisher.deliver(second));
    assert.deepEqual(readdirSync(directory),[first.request_id+'.qa']);
    const result=await publisher.resolve({request_id:first.request_id,confirmed:true});
    assert.ok(result.verified);
    assert.equal((await first.status()).decisions[0].outcome,'completed');
    await assert.rejects(publisher.deliver(first));
    assert.equal(readdirSync(directory).length,1);
    const last=await delivery();
    await publisher.deliver(last);
    assert.ok((await publisher.resolve({request_id:last.request_id,confirmed:true})).verified);
    assert.equal(readdirSync(directory).length,2);
    console.log('delivery.send: successful, ambiguous, restart, reconciliation and duplicate OK');
  } finally {publisher.close();}
  return built;
}
