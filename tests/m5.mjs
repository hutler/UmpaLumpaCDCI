// Real HTTPS, agent, C++ scene and verified ZIP. Only the Steam provider is simulated.
import assert from 'node:assert/strict';
import {execFileSync,spawn} from 'node:child_process';
import {createHash,randomUUID} from 'node:crypto';
import {copyFileSync,existsSync,mkdirSync,readFileSync,statSync,writeFileSync} from 'node:fs';
import {request} from 'node:https';
import {join,resolve} from 'node:path';
import {setup,until} from './harness.mjs';
import {cmake} from './fixtures/probe.mjs';
import {checkMigration,checkTargets} from './deployments.mjs';
import {auditStorage,interruptedUploads} from './fixtures/interrupted-upload.mjs';

const tool=cmake(), windows=process.platform==='win32';
const source=resolve(import.meta.dirname,'../examples/scene');
const fixture=join(import.meta.dirname,'fixtures/steam');
const exe=windows?'scene.exe':'scene';
const h=await setup();
const {bin,cli,dir,serverDir,serverUrl}=h;
const token=role=>readFileSync(join(serverDir,role+'.token'),'utf8').trim();
const ca=readFileSync(join(serverDir,'cert.pem'));
const save=(name,data)=>writeFileSync(join(serverDir,name),JSON.stringify(data),{mode:0o600});
const digest=file=>createHash('sha256').update(readFileSync(file)).digest('hex');
const config={project:'tide',app_id:432,depot_id:433,branch:'qa',private_beta:true,
  steamcmd:join(dir,windows?'offline.exe':'offline')};
const steam=(...args)=>cli('--role','publisher','steam',...args);
const calls=()=>readFileSync(join(dir,'calls.txt'),'utf8').trim().split('\n').length;

function post(role,body,status=200,path='channels'){
  return new Promise((resolve,reject)=>{
    const req=request(serverUrl+'/api/v1/'+path,{method:'POST',ca,agent:false,
      headers:{authorization:'Bearer '+token(role),'Content-Type':'application/json'}},res=>{
      let text='';
      res.setEncoding('utf8');
      res.on('data',chunk=>text+=chunk);
      res.on('end',()=>{
        if(res.statusCode!==status) reject(Error(res.statusCode+' '+text));
        else resolve(status===200?JSON.parse(text):text);
      });
    });
    req.on('error',reject).end(JSON.stringify(body));
  });
}
async function build(version){
  const asset=join(source,'tide.hlsl');
  const manifest=join(serverDir,'scene.json');
  save('scene.json',{
    engine:'Tide 1.0',scene:'Cove',camera:'harbor',seed:42,time_ms:1000,settings:'640x360',warmup:5,
    assets:[{path:asset,sha256:digest(asset)}],toolchain_file:'out/toolchain.json',
    build:[[tool,'-S',source,'-B','out','-DCMAKE_BUILD_TYPE=Release'],[tool,'--build','out','--config','Release'],
      [process.execPath,'-e','require("node:fs").writeFileSync("version.txt",process.argv[1])',version],
      [tool,'-E','tar','cf','Tide.zip','--format=zip','--',exe,'version.txt']],
    game:['./'+exe,'pass','cpu'],package:'Tide.zip',gpu:'software',driver:'software',timeout_secs:25,
  });
  save('tide.yml',{version:1,jobs:{game:{command:[bin('smelter-game'),manifest],timeout_secs:180,
    artifacts:['Tide.zip','game.jsonl','junit.xml','screen.png','crash.dmp']}}});
  const run_id=cli('start','tide').runs[0].run_id;
  const r=await until(()=>{
    const run=cli('status',run_id);
    return ['failed','succeeded','lost'].includes(run.status) && run;
  },200000);
  if(r.status!=='succeeded') assert.fail(JSON.stringify(r)+'\n'+cli('logs',run_id).text.slice(-1200));
  const game=cli('game',run_id);
  assert.equal(game.verdict,'passed');
  const green=cli('channels','tide').find(r=>r.active && r.channel==='latest-green');
  assert.equal(green.run_id,run_id);
  assert.equal(green.sha256,game.build.sha256);
  return {run_id,sha256:green.sha256};
}
const change=(expected_id,payload)=>({project:'tide',channel:'qa',confirm:true,request_id:randomUUID(),expected_id,...payload});
let watcher;
try {
  for(const args of [['-S',fixture,'-B','mock'],['--build','mock','--config','Release']])
    execFileSync(tool,args,{cwd:dir,windowsHide:true,timeout:120000});
  assert.ok(existsSync(config.steamcmd));
  save('projects.json',{projects:[{name:'tide',file:'tide.yml'}]});
  save('tide.yml',{version:1,jobs:{tools:{command:[tool,'--version']}}});
  let server=await h.startServer();
  const worker=h.startAgent('m5');
  for(const bad of [{branch:'default'},{branch:'public'},{private_beta:false},{app_id:0}]){
    save('steam.json',{...config,...bad});
    assert.throws(()=>steam('preview'),/only a private qa/);
  }
  save('steam.json',config);
  for(const role of ['reader','operator']){
    assert.throws(()=>cli('--role',role,'steam','once','--confirm'),/specify --role/);
    const spoof=join(dir,role);
    mkdirSync(spoof);
    copyFileSync(join(serverDir,'cert.pem'),join(spoof,'cert.pem'));
    copyFileSync(join(serverDir,role+'.token'),join(spoof,'publisher.token'));
    assert.throws(()=>execFileSync(bin('smelter'),['--server',serverUrl,'--data-dir',spoof,
      '--role','publisher','steam','preview'],{stdio:'pipe'}),/requires a publisher token/);
  }
  const first=await build('A');
  assert.equal(steam('preview').status,'no_assignment');
  const proposal=change(null,{action:'assign',...first});
  await post('reader',proposal,403);
  await post('operator',proposal,403);
  await post('publisher',{...proposal,sha256:'0'.repeat(64)},422);
  const a=await post('publisher',proposal);
  assert.equal((await post('publisher',proposal)).id,a.id);
  const preview=steam('preview');
  assert.equal(preview.delivery.sha256,first.sha256);
  assert.equal(preview.files,2);
  assert.match(preview.vdf,/"Preview" "1"/);
  assert.doesNotMatch(preview.vdf,/SetLive/);
  assert.equal(steam('history').events.length,0);
  assert.throws(()=>steam('once'),/--confirm/);
  assert.ok(!existsSync(join(dir,'calls.txt')));
  writeFileSync(join(serverDir,'steam-user.token'),'offline_builder',{mode:0o600});
  watcher=spawn(bin('smelter'),['--data-dir',serverDir,'--server',serverUrl,'--role','publisher',
    'steam','watch','--confirm'],{cwd:dir,stdio:['ignore','pipe','pipe'],windowsHide:true});
  let log='';
  for(const pipe of [watcher.stdout,watcher.stderr]) pipe.on('data',data=>log+=data);
  await until(()=>{
    if(watcher.exitCode!==null) throw Error(log);
    return log.includes('"uploaded"');
  });
  assert.doesNotMatch(log,/offline_builder|private provider/);
  assert.throws(()=>steam('once','--confirm'),/already running/);
  watcher.kill();
  await until(()=>watcher.exitCode!==null || watcher.signalCode!==null);
  const published=steam('once','--confirm');
  assert.equal(published.status,'already_published');
  assert.equal(published.build_id,872);
  assert.equal(calls(),1);
  const installed=join(dir,'installed');
  assert.equal(steam('verify',a.id,installed).stage,'verified');
  const context={h,token,config,save,digest,post,change,steam,calls};
  server=await checkMigration(context,server,a,'verified');
  writeFileSync(join(installed,'version.txt'),'corrupt');
  assert.throws(()=>steam('verify',a.id,installed),/differs/);

  const second=await build('B');
  assert.notEqual(first.sha256,second.sha256);
  const b=await post('publisher',change(a.id,{action:'assign',...second}));
  writeFileSync(join(dir,'disconnect'),'');
  assert.throws(()=>steam('once','--confirm'),/uncertain Steam result/);
  assert.throws(()=>steam('once','--confirm'),/reconcile/);
  assert.equal(calls(),2);
  const history=steam('history');
  assert.equal(history.events.at(-1).stage,'pending');
  server=await checkMigration(context,server,b,'pending');
  assert.doesNotMatch(JSON.stringify(history),/offline_builder|private provider/);
  assert.throws(()=>steam('reconcile',b.id,'--build-id','872','--confirm'),/different content/);
  steam('reconcile',b.id,'--build-id','873','--confirm');
  server=await checkMigration(context,server,b,'reconciled');
  assert.equal(steam('once','--confirm').build_id,873);
  const back=await post('publisher',change(b.id,{action:'rollback',target_id:a.id}));
  assert.equal(back.sha256,first.sha256);
  assert.equal(steam('preview').restore_build_id,872);
  // No Web API credential exists here. The restore transport is tested on loopback in Rust.
  assert.throws(()=>steam('once','--confirm'),/dedicated Steamworks publisher key/);
  assert.equal(calls(),2);
  const interrupted=await interruptedUploads(context,worker,back);
  const disposable=await build('C');
  const recent=[await build('D'),await build('E')];
  assert.equal(new Set([first,second,disposable,...recent].map(r=>r.sha256)).size,5);
  await h.stop(interrupted.worker);
  const original=cli('artifacts',first.run_id).find(item=>item.path==='Tide.zip');
  assert.equal(original.sha256,back.sha256);
  const verifyQA=stage=>{
    const active=cli('channels','tide').find(r=>r.active && r.channel==='qa');
    assert.equal(active.id,back.id);
    const out=join(dir,stage+'.zip');
    assert.equal(cli('--role','reader','fetch',active.id,'--out',out).sha256,original.sha256);
    assert.equal(statSync(out).size,original.size);
    assert.equal(digest(out),original.sha256);
  };
  await interrupted.check();
  verifyQA('before');
  const data=join(dir,'agent-m5');
  const clean=(...args)=>JSON.parse(execFileSync(bin('smelter-agent'),[
    '--data-dir',data,'cleanup','--keep-last','0','--max-work-bytes','0',...args,
  ],{encoding:'utf8',windowsHide:true}));
  const plan=clean('--dry-run');
  const work=join(data,'work',original.attempt_id);
  assert.ok(existsSync(work));
  const applied=clean('--apply','--expect-plan',plan.plan_id);
  assert.ok(applied.entries.some(e=>e.name===original.attempt_id && e.state==='removed'));
  assert.ok(!existsSync(work));
  verifyQA('after-work');
  const retire=()=>post('admin',{project:'tide',confirm:true},200,'channels/cleanup');
  assert.deepEqual(await retire(),{retired:1,deleted:1});
  assert.ok(!existsSync(join(serverDir,'artifacts',disposable.sha256)));
  assert.ok(!cli('artifacts',disposable.run_id).some(item=>item.path==='Tide.zip'));
  for(const item of recent) assert.equal(digest(join(serverDir,'artifacts',item.sha256)),item.sha256);
  assert.deepEqual(await retire(),{retired:0,deleted:0});
  verifyQA('after-retention');
  assert.throws(()=>cli('artifact-storage'),/already in use/);
  await h.stop(server);
  const reconcile=auditStorage(h,original.sha256);
  server=await h.startServer();
  await h.stop(server);
  reconcile();
  server=await h.startServer();
  await interrupted.check();
  verifyQA('after-restart');
  const out=join(dir,b.id+'.zip');
  assert.equal(cli('--role','reader','fetch',b.id,'--out',out).sha256,b.sha256);
  assert.equal(digest(out),b.sha256);
  assert.equal(cli('list').length,10);
  await checkTargets(context,server,back,second);
  console.log('M5 passed: five Tide packages, interrupted uploads, work and channel cleanup, QA fetch, restart, rollback and offline SteamCMD');
} finally {
  if(watcher && watcher.exitCode===null && watcher.signalCode===null) watcher.kill();
  await h.cleanup();
}
