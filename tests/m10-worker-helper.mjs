import assert from 'node:assert/strict';
import {spawn,execFileSync} from 'node:child_process';
import {randomUUID,createHash} from 'node:crypto';
import {readFileSync,writeFileSync,copyFileSync,mkdirSync,rmSync} from 'node:fs';
import {dirname,join} from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {testDirectory,until} from './harness.mjs';
import {setupLode} from './lode.mjs';
import {cmake} from './fixtures/probe.mjs';
import {createWorkerController} from '../scripts/m10-worker.mjs';

// PSina lab. The key stays with the worker, only the public key goes to the host.
export async function runManagedWorker({site,call,registration,claim,submit,projectId='tide',
    localProject='tide',session,epoch,binary,data,privateKey,tide}) {
  const dir=testDirectory('m10w-');
  let controller,child,exit,db;
  try {
    controller=await createWorkerController({call,installation:site.installation,origin:site.authority.origin,
      ready:site.ready,send:site.send,projectId,localProject});
    const credential=await controller.enroll({...registration,claim,submit,isolation:'trusted'});
    const file=join(dir,'session.json'),key=join(dir,'key.der');
    writeFileSync(file,JSON.stringify(credential),{mode:0o600});
    writeFileSync(key,privateKey,{mode:0o600});
    db=new DatabaseSync(join(data,'smelter.db'),{readOnly:true,timeout:3000});
    const launch=()=>session.run(epoch,'start',{request_id:randomUUID()});
    const {pipeline,run}=await (tide?tide.launch(data,launch):launch());
    const agent=join(dirname(binary),process.platform==='win32'?'smelter-agent.exe':'smelter-agent');
    child=spawn(agent,['--server','https://'+controller.address,'--ca',join(data,'cert.pem'),
      '--managed','--worker-key',key,'--token-file',file,'--data-dir',join(dir,'data')],
      {windowsHide:true,cwd:dir,stdio:'ignore'});
    exit=new Promise(resolve=>{child.once('error',resolve);child.once('close',resolve);});
    const row=await until(()=>{
      assert.equal(child.exitCode,null);
      const r=db.prepare('SELECT attempt_id,status FROM runs WHERE pipeline_id=? AND run_id=?').get(pipeline,run);
      if(['lost','failed','cancelled'].includes(r.status)) {
        assert.fail(r.status+' '+readFileSync(join(data,'logs',run+'.log'),'utf8').slice(-1200));
      }
      return r.status==='succeeded' && r;
    },tide?210000:30000);
    await controller.flush();
    const receipts=db.prepare('SELECT operation,grant_id,acked,request_id,decision_id,receipt_id FROM m10_worker_decisions WHERE attempt_id=? ORDER BY operation').all(row.attempt_id);
    assert.deepEqual(receipts.map(r=>[r.operation,r.grant_id,r.acked]),
      [['worker.claim',claim.grant_id,1],['worker.submit',submit.grant_id,1]]);
    if(tide) {
      const bound={run,attempt:row.attempt_id};
      const {hex}=await session.run(epoch,'log',{...bound,offset:0});
      assert.ok(hex.length);
      const report=await session.run(epoch,'report',bound);
      assert.equal(report.verdict,'passed');
      assert.equal((await session.run(epoch,'diagnostics',bound)).exit_code,0);
      const result=db.prepare("SELECT sha256 FROM artifacts WHERE attempt_id=? AND run_id=? AND path='Tide.zip'").get(row.attempt_id,run);
      assert.equal(hash(join(data,'artifacts',result.sha256)),result.sha256);
      row.sha256=result.sha256;
      console.log('M10 Git + Lode, updated HEAD, Tide report and archive',result.sha256);
    }
    return {pipeline,run,attempt:row.attempt_id,sha256:row.sha256,receipts};
  } finally {
    child?.kill();
    await exit;
    db?.close();
    rmSync(dir,{recursive:true,force:true,maxRetries:5});
    await controller?.close();
  }
}

function hash(path) {return createHash('sha256').update(readFileSync(path)).digest('hex');}

// Use the same software-rendered Tide scene as M6, with a new repository and
// depot. Advance both while queued. HEAD deliberately cannot compile.
export async function prepareManagedTide(game) {
  const scene=join(import.meta.dirname,'../examples/scene'),tool=cmake();
  const dir=testDirectory('m10t-'),repo=join(dir,'repo');
  const shader='assets/tide.hlsl',exe=process.platform==='win32'?'scene.exe':'scene';
  const git=(...args)=>execFileSync('git',['-c','user.name=Test','-c','user.email=t@example.invalid',
    '-c','core.autocrlf=false','-c','commit.gpgsign=false',...args],{cwd:repo,windowsHide:true});
  let depot;
  const previous=new Map();
  async function cleanup() {
    for(const [k,v] of previous) {
      if(v===undefined) delete process.env[k];
      else process.env[k]=v;
    }
    await depot?.cleanup();
    rmSync(dir,{recursive:true,force:true,maxRetries:5});
  }
  try {
    mkdirSync(repo);
    git('init','-b','main');
    for(const file of ['CMakeLists.txt','main.cpp','hardware.hpp','shader.hpp.in'])
      copyFileSync(join(scene,file),join(repo,file));
    git('add','.');git('commit','-m','Initial Tide');
    depot=await setupLode(join(dir,'depot'),path=>copyFileSync(join(scene,'tide.hlsl'),join(path,'tide.hlsl')));
    for(const [k,v] of Object.entries(depot.env)) {
      previous.set(k,process.env[k]);process.env[k]=v;
    }
    const manifest=join(dir,'scene.json');
    writeFileSync(manifest,JSON.stringify({
      engine:'Tide 1.0',scene:'Cove',camera:'harbor',seed:42,time_ms:1000,settings:'640x360',warmup:5,
      assets:[{path:shader,sha256:hash(join(scene,'tide.hlsl'))},'assets/marker.txt'],
      toolchain_file:'out/toolchain.json',gpu:'software',driver:'software',timeout_secs:30,
      build:[[process.execPath,'-e',"if(require('node:fs').readFileSync('assets/marker.txt','utf8')!=='one')process.exit(12)"],
        [tool,'-E','copy',shader,'code/tide.hlsl'],[tool,'-S','code','-B','out','-DCMAKE_BUILD_TYPE=Release'],
        [tool,'--build','out','--config','Release'],
        [tool,'-E','tar','cf','Tide.zip','--format=zip','--',exe,'assets/marker.txt']],
      game:['./'+exe,'pass','cpu'],package:'Tide.zip',
    }));
    return {cleanup,async launch(data,enqueue) {
      const file=join(data,'game.yml'),original=readFileSync(file);
      const sources=[{kind:'git',url:repo,path:'code'},{kind:'lode',url:depot.url,path:'assets'}];
      try {
        writeFileSync(file,JSON.stringify({version:1,sources,jobs:{build:{command:[game,manifest],
          artifacts:['Tide.zip','game.jsonl','junit.xml','screen.png','crash.dmp'],timeout_secs:200}}}));
        const ticket=await enqueue();
        writeFileSync(join(repo,'main.cpp'),'#error wrong revision\n');
        git('commit','-am','Break HEAD');
        depot.advance();
        return ticket;
      } finally {writeFileSync(file,original);}
    }};
  } catch(e) {await cleanup();throw e;}
}
