// Real TLS worker, source, SQLite, queue and artifacts. Only the issuer is a
// double here. This test is intentionally independent of live PSina.
import assert from 'node:assert/strict';
import {spawn,execFileSync} from 'node:child_process';
import {randomUUID,generateKeyPairSync,verify,createHash} from 'node:crypto';
import {mkdirSync,writeFileSync,readFileSync} from 'node:fs';
import {request} from 'node:https';
import {join} from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {setup,until} from './harness.mjs';
import {setupLode} from './lode.mjs';
import {openSmelterHost} from '../scripts/psina-host.mjs';
import {syncM10} from '../scripts/m10-mode.mjs';
import {createWorkerController} from '../scripts/m10-worker.mjs';
import {extension} from '../scripts/m10-authority.mjs';

const installation='ci-a',projectId='tide',localProject='Tide',local_id='operator',subject=randomUUID();
const {privateKey,publicKey}=generateKeyPairSync('ed25519');
const public_key=Buffer.from(publicKey.export({format:'jwk'}).x,'base64url').toString('hex');
const domain=Buffer.from('PSina/machine/v1\0');
const grant=()=>({grant_id:randomUUID(),generation:1});
const worker={kind:'worker',project_id:projectId,local_project:localProject,operations:['worker.claim','worker.submit'],
  executor_id:'node-one',version:1,isolation:'trusted',claim:grant(),submit:grant(),
  owner_id:randomUUID(),public_key};
const job_id=randomUUID(),decisions=new Map(),reports=new Map(),errors=[];
let fault,checks=0;
async function send(msg) {
  if(msg.action==='machine-result') {
    if(fault==='report') throw Error('confirmation unavailable');
    assert.equal(decisions.get(msg.request_id).decision_id,msg.decision_id);
    if(reports.has(msg.request_id)) assert.deepEqual(reports.get(msg.request_id),msg);
    reports.set(msg.request_id,msg);
    return {ok:true,late:false};
  }
  assert.equal(msg.action,'machine');
  const raw=Buffer.from(msg.proof.payload,'base64url');
  assert.ok(verify(null,Buffer.concat([domain,raw]),publicKey,Buffer.from(msg.proof.signature,'base64url')));
  const payload=JSON.parse(raw);
  assert.equal(payload.public_key,public_key);
  assert.equal(payload.project_id,projectId);
  assert.equal(payload.object_id,localProject);
  assert.deepEqual(payload.params,{isolation:'trusted'});
  const name=payload.operation.split('.')[1];
  assert.equal(worker[name].grant_id,payload.grant_id);
  if(fault==='unavailable') throw Error('issuer offline');
  if(fault==='partial' && name==='submit') return {ok:false};
  if(payload.action==='reserve') {
    assert.ok(!decisions.has(payload.request_id));
    decisions.set(payload.request_id,{payload,decision_id:randomUUID()});
  } else {
    assert.equal(payload.action,'continue');
    assert.deepEqual(payload,{...decisions.get(payload.request_id).payload,action:'continue'});
    checks++;
  }
  return {ok:true,kind:fault==='service'?'service':'worker',owner_id:worker.owner_id,
    job_id:fault==='mixed' && name==='submit'?randomUUID():job_id,
    generation:payload.generation,decision_id:decisions.get(payload.request_id).decision_id,
    payload,ttl_ms:fault==='expired'?0:2200};
}
function gitSource(repo) {
  mkdirSync(repo);
  const git=(...args)=>execFileSync('git',['-c','user.name=Test','-c','user.email=t@example.invalid',
    '-c','commit.gpgsign=false',...args],{cwd:repo,windowsHide:true});
  git('init','-b','main');
  function commit(value) {
    writeFileSync(join(repo,'marker.txt'),value);
    git('add','.');git('commit','-m',value);
  }
  commit('one');
  return {url:repo,advance:()=>commit('two')};
}

const h=await setup();
const {dir,bin,serverDir,vcs}=h;
const keyFile=join(dir,'worker.der');
writeFileSync(keyFile,privateKey.export({format:'der',type:'pkcs8'}),{mode:0o600});
const cert=join(serverDir,'cert.pem');
const children=new Set();
let source,host,controller,db;
const call=async q=>{
  try{return await host.call(q);}
  catch(e){throw Error(q.op+' '+e.code,{cause:e});}
};
const actor={installation,kind:'human',actor:subject,local_id,project:localProject,membership:projectId};
const session=randomUUID();
const submit=(request_id=randomUUID(),op='start',pipeline)=>call({...actor,op,request_id,pipeline,
  deadline:Date.now()+4500,origin:{project_id:projectId,session,assignment_id:subject,assignment_version:1}});
async function enroll() {
  const credential=await controller.enroll(worker);
  const file=join(dir,credential.agent_id+'.json');
  writeFileSync(file,JSON.stringify(credential),{mode:0o600});
  const proc=spawn(bin('smelter-agent'),['--managed','--worker-key',keyFile,'--server','https://'+controller.address,'--ca',cert,
    '--token-file',file,'--data-dir',join(dir,credential.agent_id)],
    {cwd:dir,stdio:'ignore',windowsHide:true});
  children.add(proc);
  proc.once('exit',()=>children.delete(proc));
  return {proc,credential};
}
function status(path,token,method='GET',headers={}) {
  return new Promise((resolve,reject)=>{
    request('https://'+controller.address+'/api/v1/'+path,{method,headers:{authorization:'Bearer '+token,...headers},
      ca:readFileSync(cert),agent:false,signal:AbortSignal.timeout(3000)},res=>{
      res.resume();resolve(res.statusCode);
    }).on('error',reject).end();
  });
}
const row=run=>db.prepare('SELECT * FROM runs WHERE run_id=?').get(run);
async function wait(run,status) {
  return until(()=>{
    const r=row(run);
    if(['failed','lost','cancelled'].includes(r.status) && r.status!==status)
      throw Error(JSON.stringify(r));
    return r.status===status && r;
  },15000);
}
try {
  const repo=join(dir,'repo');
  source=vcs==='lode'?await setupLode(repo):gitSource(repo);
  Object.assign(process.env,source.env);
  const file=join(serverDir,'tide.yml');
  writeFileSync(join(serverDir,'projects.json'),JSON.stringify({projects:[{name:localProject,file:'tide.yml'}]}));
  const jobs={
    compile:{requires:{disk_mb:1},command:[process.execPath,'-e',`
      const fs=require('node:fs');
      if(process.env.LODE_TOKEN_FILE || process.env.PSINA_ACCESS_TOKEN) process.exit(1);
      const value=fs.readFileSync('src/marker.txt','utf8');
      if(value!=='one') process.exit(2);
      console.log('pinned '+value);
      fs.writeFileSync('product.bin',value);`],artifacts:['product.bin']},
    verify:{needs:['compile'],inputs:[{from:'compile',path:'product.bin'}],command:[process.execPath,'-e',
      "if(require('node:fs').readFileSync('product.bin','utf8')!=='one') process.exit(3);console.log('verified');"]}};
  writeFileSync(file,JSON.stringify({version:1,sources:[{kind:vcs,url:source.url,branch:'main',path:'src'}],jobs}));
  host=await openSmelterHost(bin('smelter'),serverDir);
  await call({op:'link',installation,local_id,subject,project:localProject});
  const transition=(mode,sequence)=>syncM10({call},{installation,mode,pilot:mode==='pilot'?[local_id]:[],
    sequence,last_ack:sequence,generation:1,inventory_id:randomUUID(),owner_confirmed:true,local_confirmed:true,
    capability:extension,captured_at:Date.now()});
  await transition('pilot',1);
  await assert.rejects(call({op:'worker-listen',installation,capability:extension,listen:'127.0.0.1:0'}));
  await transition('managed',2);
  await call({op:'m10-membership',installation,local_id,subject,project:localProject,project_id:projectId});
  db=new DatabaseSync(join(serverDir,'smelter.db'),{readOnly:true,timeout:3000});
  const origin=async pipeline_id=>{
    const v=await call({op:'m10-origin',installation,pipeline_id});
    assert.equal(v.session,session);
    return {allowed:fault!=='origin',ttl_ms:3000};
  };
  controller=await createWorkerController({call,installation,projectId,localProject,send,origin,ready:()=>true,onError:e=>errors.push(e)});
  for(const wrong of [{project_id:'other'},{kind:'service'},{operations:['worker.claim']},{submit:worker.claim}])
    await assert.rejects(controller.enroll({...worker,...wrong}));
  const id=randomUUID();
  const first=await submit(id);
  assert.deepEqual(await submit(id),first);
  source.advance();
  fault='report';
  const initial=await enroll();
  await assert.rejects(controller.enroll(worker));
  const compiled=await wait(first.run,'succeeded');
  const verification=db.prepare("SELECT run_id FROM runs WHERE pipeline_id=? AND name='verify'").get(first.pipeline);
  await wait(verification.run_id,'succeeded');
  const artifact=db.prepare('SELECT * FROM artifacts WHERE attempt_id=?').get(compiled.attempt_id);
  assert.equal(artifact.sha256,createHash('sha256').update('one').digest('hex'));
  assert.ok(readFileSync(join(serverDir,'logs',first.run+'.log'),'utf8').includes('pinned one'));
  await assert.rejects(controller.flush());
  fault=null;
  await controller.flush();
  assert.equal(reports.size,4);
  const prior=compiled.attempt_id;
  assert.equal(await status('attempts/'+prior+'/artifact?path=product.bin',initial.credential.token,'PUT'),401);
  assert.equal(await status('attempts/'+prior+'/artifact?path=product.bin',readFileSync(join(serverDir,'admin.token'),'utf8').trim(),'PUT'),401);
  assert.equal(await status('runs/'+first.run+'/artifacts',initial.credential.token),404);
  assert.equal(await status('agent',initial.credential.token,'GET',{connection:'Upgrade',upgrade:'websocket',
    'sec-websocket-version':'13','sec-websocket-key':Buffer.alloc(16).toString('base64')}),409);
  const retry=await submit(randomUUID(),'retry',first.pipeline);
  const replay=await wait(retry.run,'succeeded');
  assert.notEqual(replay.attempt_id,prior);
  const retryVerify=db.prepare("SELECT run_id FROM runs WHERE pipeline_id=? AND name='verify'").get(retry.pipeline);
  await wait(retryVerify.run_id,'succeeded');
  assert.equal(db.prepare('SELECT sha256 FROM artifacts WHERE attempt_id=?').get(replay.attempt_id).sha256,artifact.sha256);
  await controller.revoke(worker.executor_id);
  await until(()=>!children.has(initial.proc));
  assert.equal(await status('attempts/'+prior+'/artifact?path=product.bin',initial.credential.token,'PUT'),401);
  console.log('M10',vcs,'worker completed pinned build and verified artifact',artifact.sha256);
  // A denial on either half must leave the same run in the queue.
  const slow=timeout_secs=>writeFileSync(file,JSON.stringify({version:1,jobs:{wait:{
    command:[process.execPath,'-e',"console.log('running');setTimeout(()=>{},30000)"],
    timeout_secs,safe_retry:true}}}));
  slow(20);
  const pending=await submit();
  for(const denial of ['origin','expired','partial','service','mixed']) {
    fault=denial;
    const before=decisions.size;
    const conn=await enroll();
    await until(()=>!children.has(conn.proc),10000);
    assert.equal(row(pending.run).status,'queued');
    assert.equal(row(pending.run).attempt_id,null);
    if(denial==='origin') assert.equal(decisions.size,before);
    else assert.ok(decisions.size>before);
    if(denial==='partial') assert.equal(reports.get([...decisions.keys()].at(-1)).outcome,'cancelled');
  }
  fault=null;
  const connected=await enroll();
  const running=await wait(pending.run,'running');
  const startChecks=checks;
  await until(()=>checks>=startChecks+2);
  assert.equal(row(pending.run).status,'running');
  const cancel=attempt=>call({...actor,op:'cancel',run:pending.run,attempt,deadline:Date.now()+4500});
  await assert.rejects(cancel(prior));
  await cancel(running.attempt_id);
  await wait(pending.run,'cancelled');
  slow(1);
  const timed=await submit();
  await wait(timed.run,'failed');
  assert.match(row(timed.run).reason,/timeout|timed out/);
  slow(20);
  const offline=await submit();
  const interrupted=await wait(offline.run,'running');
  fault='unavailable';
  await wait(offline.run,'lost');
  await until(()=>!children.has(connected.proc));
  assert.equal(db.prepare('SELECT count(*) n FROM runs WHERE pipeline_id=?').get(offline.pipeline).n,1);
  assert.equal(await status('attempts/'+interrupted.attempt_id+'/artifact?path=product.bin',connected.credential.token,'PUT'),401);
  fault=null;
  const reconnection=await enroll();
  const dropped=await submit();
  await wait(dropped.run,'running');
  reconnection.proc.kill();
  await wait(dropped.run,'lost');
  assert.equal(row(offline.run).status,'lost');
  assert.ok(errors.some(e=>e.code==='denied'));
  console.log('M10 worker: rejections, paired renewal, cancellation, timeout, lost and no replay OK');
} finally {
  await controller?.close();
  for(const child of children) child.kill();
  await until(()=>!children.size);
  db?.close();
  await host?.close();
  await source?.cleanup?.();
  await h.cleanup();
}
