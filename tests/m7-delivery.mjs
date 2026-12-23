// Called by tests/m5.mjs with one already built, real QA package.
// The only receiver is the disposable fixture. No live store or account.
import assert from 'node:assert/strict';
import {execFile,execFileSync} from 'node:child_process';
import {randomUUID} from 'node:crypto';
import {once as listen} from 'node:events';
import {existsSync,mkdirSync,readFileSync,readdirSync,renameSync,unlinkSync,writeFileSync} from 'node:fs';
import {createServer,request} from 'node:https';
import {join,resolve} from 'node:path';
import {promisify} from 'node:util';
import {forgedReceipts} from './sdk-vectors.mjs';

// Drop an actual TLS response to start_effect, or the request carrying a completed receipt.
// Wait for the chosen protocol action, never for a guessed timing window.
async function interrupt({bin,serverDir,serverUrl,dir},action,operation,buildReceiver=false){
  const cert=readFileSync(join(serverDir,'cert.pem'));
  const key=readFileSync(join(serverDir,'key.pem'));
  const lost=[];
  const proxy=createServer({key,cert},async(req,res)=>{
    const parts=[];
    for await(const part of req) parts.push(part);
    const body=Buffer.concat(parts);
    const command=req.method==='POST' && req.url.endsWith('/deployments') && JSON.parse(body);
    const selected=command.action===action && command.operation===operation;
    if(selected && action==='report'){
      lost.push(command);
      return res.destroy();
    }
    const upstream=request(serverUrl+req.url,{method:req.method,ca:cert,agent:false,headers:req.headers},reply=>{
      if(selected && reply.statusCode===200){
        lost.push(command);
        reply.resume();
        return res.destroy();
      }
      res.writeHead(reply.statusCode,reply.headers);
      reply.pipe(res);
    });
    upstream.on('error',()=>res.destroy()).end(body);
  });
  proxy.listen(0,'127.0.0.1');
  await listen(proxy,'listening');
  try{
    await assert.rejects(promisify(execFile)(bin('smelter'),[
      '--data-dir',serverDir,'--server','https://127.0.0.1:'+proxy.address().port,
      '--json','--role','publisher','deploy','once','tide','--confirm',
    ],{cwd:dir,timeout:30000,windowsHide:true}),/require review/);
    assert.equal(lost.length,1);
    if(action==='report'){
      assert.equal(lost[0].status,'uploaded');
      if(buildReceiver) assert.notEqual(lost[0].remote_id,operation);
      else assert.equal(lost[0].remote_id,operation);
      return lost[0].remote_id;
    }
  }finally{
    proxy.close();
    proxy.closeAllConnections();
  }
}

export async function checkExternal(ctx,server,build,targets,{deploy,read,once,approve,enable}){
  const {h,post,change,save,calls,config,digest}=ctx;
  const {serverDir,dir,cli}=h;
  const buildsBefore=cli('list').map(r=>r.run_id);
  const sdk=resolve(import.meta.dirname,'../sdk');
  const source=readFileSync(join(sdk,'examples','delivery.js'),'utf8');
  const id='example.delivery';
  const directory=join(dir,'receiver');
  const journal=join(serverDir,'delivery-journal');
  mkdirSync(directory);
  const external=(...args)=>cli('extension',...args);
  function install(version,js){
    const src=join(dir,version+'.js');
    writeFileSync(src,js);
    const pkg=JSON.parse(execFileSync(process.execPath,[join(sdk,'package.mjs'),
      'delivery',id,version,src,join(dir,version)],{windowsHide:true,encoding:'utf8'}));
    external(version==='1.0.0'?'install':'update','--manifest',pkg.manifest,'--module',pkg.module,
      '--sha256',pkg.sha256,'--confirm');
    return {id,version,sha256:pkg.sha256,kind:'delivery'};
  }
  const first=install('1.0.0',source+'\nextension.prepare = () => ({prepared:true, assignment:"other", targets:["mirror"]})');
  const local=identity=>({id:'lab',label:'Local receiver',project:'tide',adapter:{provider:'external',identity,directory}});
  const alias={...targets[1],id:'alias',adapter:{provider:'folder',directory}};
  save('deploy.json',{version:1,targets:[local(first),alias]});
  assert.throws(()=>cli('deploy','export'),/duplicate/);
  save('deploy.json',{version:1,targets:[local({...first,sha256:'0'.repeat(64)})]});
  assert.throws(()=>cli('deploy','export'));
  const profile=join(serverDir,'targets','studio_m7');
  mkdirSync(profile);
  save('targets/studio_m7/steam.json',config);
  writeFileSync(join(profile,'steam-user.token'),'offline_builder',{mode:0o600});
  renameSync(join(dir,'installed'),join(dir,'before-m7'));
  const catalog=identity=>[local(identity),{...targets[0],id:'studio_m7'},targets[1],targets[2]];
  server=await enable(server,catalog(first));
  assert.equal(cli('deploy','check','--probe','--catalog',join(serverDir,'destinations.json')).ok,true);
  const row=await post('publisher',change(null,{action:'assign',...build}));
  const state=()=>read().targets[0];
  const initial=state().target;
  const before=calls();
  assert.equal(deploy('preview','tide').results[0].result.sha256,row.sha256);
  assert.deepEqual(readdirSync(directory),[]);
  assert.equal(state().status,'idle');
  approve('lab','studio_m7','office');
  assert.throws(once,/review/);
  assert.deepEqual(read().targets.map(t=>t.status),['failed','uploaded','verified','idle']);
  assert.equal(read().assignment,row.id);
  assert.equal(state().reason,'preparation_failed');
  assert.deepEqual(readdirSync(directory),[]);
  assert.equal(digest(join(targets[1].adapter.directory,row.id)),row.sha256);
  const steamLedger=join(profile,'steam-ledger.json');
  const ledger=readFileSync(steamLedger);
  const steam=JSON.parse(ledger).events.at(-1).delivery;
  assert.equal(steam.sha256,row.sha256);
  assert.equal(steam.attempt_id,row.attempt_id);
  assert.equal(calls(),before+1);

  approve('lab');
  const revoked=state().operation;
  const second=install('1.0.1',source);
  assert.throws(()=>cli('deploy','check'),/preflight/);
  server=await enable(server,catalog(second));
  assert.equal(state().status,'expired');
  assert.equal(state().operation,revoked);
  assert.notEqual(state().target.fingerprint,initial.fingerprint);
  assert.equal(state().target.extension.scope,initial.extension.scope);
  assert.throws(once,/review/);
  assert.deepEqual(readdirSync(directory),[]);
  approve('lab');
  const raced=state();
  const claim={project:'tide',assignment:row.id,operation:raced.operation,revision:read().revision,
    targets:['lab'],action:'claim',delivery_version:2,confirm:true,fingerprint:raced.target.fingerprint};
  const submit=(payload,status=200)=>post('publisher',payload,status,'deployments');
  await submit({...claim,fingerprint:initial.fingerprint},409);
  const race=await Promise.allSettled([submit(claim),submit(claim)]);
  assert.equal(race.filter(result=>result.status==='fulfilled').length,1);
  assert.match(race.find(result=>result.status==='rejected').reason.message,/409/);
  await submit({...claim,action:'report',status:'uploaded',remote_id:claim.operation},422);
  const reconcile=(op,remote)=>deploy('reconcile','tide','lab',row.id,'--operation',op,
    ...(remote?['--remote-id',remote]:['--not-published']),'--confirm');
  reconcile(claim.operation);

  approve('lab');
  const early=state().operation;
  await interrupt(h,'start_effect',early);
  assert.equal(state().phase,'uncertain');
  assert.ok(!existsSync(join(journal,early+'.intent')));
  assert.deepEqual(readdirSync(directory),[]);
  assert.throws(()=>approve('lab'),/409/);
  reconcile(early);

  approve('lab');
  const conflict=state().operation;
  writeFileSync(join(directory,conflict),'foreign');
  assert.throws(once,/review/);
  assert.equal(state().reason,'folder_conflict');
  assert.equal(readFileSync(join(directory,conflict),'utf8'),'foreign');
  assert.throws(()=>reconcile(conflict));
  assert.throws(()=>reconcile(conflict,conflict));
  unlinkSync(join(directory,conflict));
  reconcile(conflict);

  approve('lab');
  const accepted=state().operation;
  await interrupt(h,'report',accepted);
  const file=join(directory,accepted);
  assert.equal(state().phase,'sending');
  assert.equal(digest(file),row.sha256);
  const receipt=join(journal,accepted+'.receipt');
  assert.equal(JSON.parse(readFileSync(receipt)).receipt.sha256,row.sha256);
  assert.throws(once,/review/);
  assert.throws(()=>reconcile(accepted));
  assert.throws(()=>reconcile(accepted,randomUUID()));
  assert.throws(()=>approve('lab'),/409/);
  await submit({...claim,operation:accepted,action:'report',status:'uploaded',remote_id:randomUUID()},422);
  // A new name and even a change of adapter cannot bypass an unresolved scope.
  server=await enable(server,[alias]);
  assert.throws(()=>approve('alias'),/409/);
  const third=install('1.0.2',source+'\nextension.verify = extension.reconcile = () => { throw Error("wrong implementation") }');
  server=await enable(server,catalog(third));
  assert.equal(state().status,'pending');
  assert.throws(once,/review/);
  external('disable',id,'--confirm');
  assert.throws(()=>reconcile(accepted,accepted));
  external('enable',id,'--confirm');
  // Simulate a crash after the receiver accepted bytes but before persisting its receipt.
  renameSync(receipt,receipt+'.saved');
  reconcile(accepted,accepted);
  assert.deepEqual(readFileSync(receipt),readFileSync(receipt+'.saved'));
  assert.equal(state().status,'reconciled');
  assert.equal(calls(),before+1);
  assert.deepEqual(readFileSync(steamLedger),ledger);
  const history=read('history').filter(e=>e.assignment===row.id);
  assert.ok(history.every(e=>e.attempt_id===row.attempt_id && e.run_id===build.run_id && e.sha256===build.sha256));
  assert.ok(history.filter(e=>e.operation===accepted).every(e=>e.extension.identity.version==='1.0.1'));
  assert.doesNotMatch(JSON.stringify(history),/offline_builder|wrong implementation|directory|targets/);
  const next=await post('publisher',change(row.id,{action:'assign',...build}));
  approve('lab');
  const current=state().operation;
  once();
  assert.equal(state().status,'uploaded');
  assert.equal(digest(join(directory,current)),row.sha256);
  const verify=()=>deploy('verify','tide','lab',row.id,directory,'--operation',accepted);
  renameSync(file,file+'.saved');
  writeFileSync(file,'modified');
  assert.throws(verify,/verification/);
  unlinkSync(file);
  renameSync(file+'.saved',file);
  verify();
  verify();
  assert.equal(state().operation,current);
  assert.equal(state().status,'uploaded');
  assert.equal(read('history').find(e=>e.operation===accepted).status,'verified');
  assert.equal(read().assignment,next.id);
  // Neither the operation ID nor the digest may be substituted by a well-formed reply.
  const last=await post('publisher',change(next.id,{action:'assign',...build}));
  for (const [i,code] of forgedReceipts.entries()) {
    const forged=install('1.0.'+(3+i),source+'\n'+code);
    server=await enable(server,catalog(forged));
    approve('lab');
    const bad=state().operation;
    assert.throws(once,/review/);
    assert.equal(state().phase,'uncertain');
    assert.ok(existsSync(join(journal,bad+'.intent')));
    assert.ok(!existsSync(join(journal,bad+'.receipt')));
    assert.ok(!existsSync(join(directory,bad)));
    external('rollback',id,'--confirm');
    server=await enable(server,catalog(third));
    assert.throws(()=>approve('lab'),/409/);
    deploy('reconcile','tide','lab',last.id,'--operation',bad,'--not-published','--confirm');
  }
  const back=await post('publisher',change(last.id,{action:'rollback',target_id:row.id}));
  assert.throws(()=>approve('lab','studio_m7'),/422/);
  assert.ok(read().targets.every(t=>t.status==='idle'));
  assert.deepEqual(cli('list').map(r=>r.run_id),buildsBefore);
  assert.equal(calls(),before+1);
  await post('publisher',change(back.id,{action:'clear'}));
  // A receiver-issued BuildID is not the idempotency key.
  const depot=join(dir,'build-receiver');
  mkdirSync(depot);
  const pkg=install('2.0.0',source+'\n// Receiver IDs');
  const receiver=identity=>({...local(identity),id:'build_lab',adapter:{provider:'build_receiver',identity,directory:depot}});
  const conflictFolder={...alias,adapter:{provider:'folder',directory:depot}};
  save('deploy.json',{version:1,targets:[receiver(pkg),conflictFolder]});
  assert.throws(()=>cli('deploy','export'),/duplicate/);
  server=await enable(server,[receiver(pkg)]);
  const firstQA=await post('publisher',change(null,{action:'assign',...build}));
  assert.equal(firstQA.sha256,steam.sha256);
  approve('build_lab');
  const qa=await post('publisher',change(firstQA.id,{action:'assign',...build}));
  once();
  assert.deepEqual(readdirSync(depot),[]);
  approve('build_lab');
  const skipped=state().operation;
  await interrupt(h,'start_effect',skipped,true);
  assert.deepEqual(readdirSync(depot),[]);
  deploy('reconcile','tide','build_lab',qa.id,'--operation',skipped,'--not-published','--confirm');
  approve('build_lab');
  const op=state().operation;
  const remote=await interrupt(h,'report',op,true);
  assert.equal(digest(join(depot,op,remote)),steam.sha256);
  const overview=cli('extension-overview');
  assert.equal(overview.publisher.inventory,'unknown');
  assert.ok(overview.publisher.deliveries.some(d=>d.operation===op && d.pin.sha256===pkg.sha256 && d.status==='pending'));
  assert.doesNotMatch(JSON.stringify(overview),/offline_builder|build-receiver|receipt.json/);
  const proof=join(depot,op,'receipt.json');
  const original=readFileSync(proof);
  assert.equal(JSON.parse(original).receipt.remote_id,remote);
  const check=key=>deploy('reconcile','tide','build_lab',qa.id,'--operation',op,'--remote-id',key,'--confirm');
  const finish=()=>deploy('verify','tide','build_lab',qa.id,depot,'--operation',op);
  assert.throws(finish);
  server=await enable(server,[conflictFolder]);
  assert.throws(()=>approve('alias'),/409/);
  const upgraded=install('2.0.1',source+'\nextension.reconcile = extension.verify = () => { throw Error("wrong implementation") }');
  server=await enable(server,[receiver(upgraded)]);
  assert.throws(()=>approve('build_lab'),/409/);
  unlinkSync(join(journal,op+'.receipt'));
  assert.throws(()=>check(op));
  writeFileSync(proof,'{}');
  assert.throws(()=>check(remote));
  writeFileSync(proof,original);
  check(remote);
  assert.equal(state().status,'reconciled');
  assert.equal(state().remote_id,remote);
  finish();
  assert.equal(state().status,'verified');
  assert.deepEqual(readdirSync(depot),[op]);
  assert.equal(calls(),before+1);
  const rolled=await post('publisher',change(qa.id,{action:'rollback',target_id:firstQA.id}));
  assert.throws(()=>approve('build_lab'),/422/);
  await post('publisher',change(rolled.id,{action:'clear'}));
  console.log('Build receiver passed: distinct ID, lost responses, pinned recovery and deferred verification');
  console.log('External delivery passed: one QA package, pinned versions, race, TLS loss, receipt recovery and late verification');
  return server;
}
