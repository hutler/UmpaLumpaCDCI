// Release acceptance on installed binaries, real Git, Lode, CMake and Tide.
// With a pinned Docker image the same installation checks shelves before merge.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {createHash,randomBytes,randomUUID} from 'node:crypto';
import {copyFileSync,mkdirSync,readFileSync,renameSync,writeFileSync} from 'node:fs';
import {request} from 'node:https';
import {cpus,release} from 'node:os';
import {join,resolve} from 'node:path';
import {setup,until} from './harness.mjs';
import {installed} from './fixtures/installed.mjs';
import {cmake} from './fixtures/probe.mjs';
import {setupLode} from './lode.mjs';
import {metadata} from '../examples/build-metadata.mjs';

const tool=cmake(), image=process.env.SMELTER_TEST_IMAGE;
const source=resolve(process.env.SMELTER_SCENE || join(import.meta.dirname,'../examples/scene'));
const exe=process.platform==='win32'?'scene.exe':'scene';
// Exercise the previous release, upgrade and rollback in disposable installations.
const baseline=process.env.SMELTER_UPGRADE_FROM;
const legacy=process.env.SMELTER_UPGRADE_VERSION==='1.3.0';
const fromVersion=process.env.SMELTER_UPGRADE_VERSION??'1.4.0';
assert(['1.3.0','1.3.1','1.4.0'].includes(fromVersion));
const previousVersion='smelter '+fromVersion, targetVersion='smelter 1.4.1';
let candidate,installation;
const h=await setup(options=>{
  candidate=options.dirBin;
  installation=installed({...options,dirBin:baseline ? resolve(baseline) : candidate,upgrade:Boolean(baseline)});
  return installation;
});
const {dir,bin,serverDir,serverUrl,cli}=h;
const result={os:process.platform,release:release(),cpu:cpus()[0].model,installMs:h.installMs,
  isolated:Boolean(image),signedPackage:Boolean(process.env.SMELTER_TEST_PUBLIC_KEY)};
const save=(name,data)=>writeFileSync(join(serverDir,name),JSON.stringify(data),{mode:0o600});
const hash=file=>createHash('sha256').update(readFileSync(file)).digest('hex');
const read=file=>readFileSync(file,'utf8').trim();
const elapsed=start=>Math.round(performance.now()-start);
const run=(file,args,opts={})=>execFileSync(file,args,{windowsHide:true,encoding:'utf8',timeout:60000,...opts}).trim();

function diagnose(run_id) {
  const commands=[
    {method:'initialize',params:{protocolVersion:'2025-11-25',capabilities:{},clientInfo:{name:'Smelter',version:'1.0'}}},
    {method:'notifications/initialized'},
    {method:'tools/call',params:{name:'get_diagnostics',arguments:{run_id}}},
  ];
  const input=commands.map((c,id)=>JSON.stringify({jsonrpc:'2.0',...c,...(id===1?{}:{id})})).join('\n')+'\n';
  const lines=run(bin('smelter'),['--server',serverUrl,'--data-dir',serverDir,'--role','reader','mcp'],{input});
  const reply=JSON.parse(lines.split('\n').at(-1));
  assert.equal(reply.id,2);
  return JSON.parse(reply.result.content[0].text);
}

async function terminal(p,expected='succeeded'){
  const final=await until(()=>{
    const r=cli('details',p.pipeline_id);
    return ['failed','succeeded','cancelled','lost'].includes(r.status) && r;
  },240000);
  if(final.status!==expected) assert.fail(JSON.stringify(final.runs)+' '+cli('logs',p.runs[0].run_id).text.slice(-1800));
  return final;
}
function assign(run_id,sha256) {
  return new Promise((resolve,reject)=>{
    const req=request(serverUrl+'/api/v1/channels',{method:'POST',agent:false,ca:readFileSync(join(serverDir,'cert.pem')),
      headers:{'Content-Type':'application/json',authorization:'Bearer '+read(join(serverDir,'publisher.token'))}},res=>{
      let text='';
      res.setEncoding('utf8');
      res.on('data',chunk=>text+=chunk);
      res.on('end',()=>res.statusCode===200?resolve(JSON.parse(text)):reject(Error(text)));
    });
    req.on('error',reject).end(JSON.stringify({action:'assign',project:'tide',channel:'qa',
      request_id:randomUUID(),expected_id:null,run_id,sha256,confirm:true}));
  });
}

let depot;
try {
  assert.equal(run(bin('smelter'),['--version']),baseline?previousVersion:targetVersion);
  if(baseline) result.upgradePair=[previousVersion,targetVersion];
  const begin=performance.now();
  const repo=join(dir,'git');
  mkdirSync(repo);
  const git=(...args)=>run('git',['-c','user.name=Smelter test','-c','user.email=test@example.invalid',
    '-c','core.autocrlf=false','-c','commit.gpgsign=false',...args],{cwd:repo});
  git('init','-b','main');
  for(const name of ['CMakeLists.txt','main.cpp','hardware.hpp','shader.hpp.in'])
    copyFileSync(join(source,name),join(repo,name));
  const original=readFileSync(join(source,'main.cpp'),'utf8');
  function commit(value){
    writeFileSync(join(repo,'main.cpp'),'const int buildNumber = '+value+';\n'+original);
    git('add','.');
    git('commit','-m','Tide '+value);
    return git('rev-parse','HEAD');
  }
  const broken=commit('UNKNOWN_VERSION');
  depot=await setupLode(join(dir,'depot'),path=>copyFileSync(join(source,'tide.hlsl'),join(path,'tide.hlsl')));
  Object.assign(process.env,depot.env,{VSLANG:'1033',LC_ALL:'C'});
  const sources=[{kind:'git',url:repo,path:'code'},{kind:'lode',url:depot.url,path:'assets'}];
  const shader='assets/tide.hlsl';
  save('scene.json',{
    engine:'Tide 1.0',scene:'Cove',camera:'harbor',seed:42,time_ms:1000,settings:'640x360',warmup:5,
    assets:[{path:shader,sha256:hash(join(source,'tide.hlsl'))},'assets/marker.txt'],
    toolchain_file:'out/toolchain.json',gpu:'software',driver:'software',timeout_secs:30,
    build:[[tool,'-E','copy',shader,'code/tide.hlsl'],[tool,'-S','code','-B','out','-DCMAKE_BUILD_TYPE=Release'],
      [tool,'--build','out','--config','Release'],
      [tool,'-E','tar','cf','Tide.zip','--format=zip','--',exe,'assets/marker.txt']],
    game:['./'+exe,'pass','cpu'],package:'Tide.zip',
  });
  const scene=join(serverDir,'scene.json');
  save('tide.yml',{version:1,sources,jobs:{tide:{command:[bin('smelter-game'),scene],
    artifacts:['Tide.zip','game.jsonl','junit.xml','screen.png','crash.dmp'],timeout_secs:200}}});
  save('projects.json',{projects:[{name:'tide',file:'tide.yml'}]});
  const check='smelter/tide';
  if(image){
    const api=depot.env.LODE_SERVER,read_token_file=depot.env.LODE_TOKEN_FILE;
    const token_file=depot.identity('ci-review','read','checks');
    save('publishers.json',[{id:'review',provider:'lode',api,token_file,read_token_file}]);
    writeFileSync(join(serverDir,'hook.secret'),randomBytes(32).toString('hex'),{mode:0o600});
    save('events.json',{triggers:[{id:'shelf',kind:'lode_shelf',repository:'game',source:'assets',
      branch:'main',api,file:'review.yml',publisher:'review',check,read_token_file,secret_file:'hook.secret',poll_secs:1}]});
    save('review.yml',{version:1,sources,jobs:{inspect:{command:['/bin/sh','-ec',
      'test "$(id -u)" != 0; test ! -e /sys/class/net/eth0; test -s assets/tide.hlsl; '+
      'test "$(cat assets/marker.txt)" = two; grep -q "buildNumber = 2;" code/main.cpp']}}});
  }
  let server=await h.startServer();
  const connect=performance.now();
  let worker=h.startAgent('trusted');
  const smoke=cli('run','--',process.execPath,'--version').run_id;
  await until(()=>cli('status',smoke).status==='succeeded');
  result.connectThroughSmokeMs=elapsed(connect);
  const isolated=image && h.startAgent('isolated',['--isolation-image',image]);

  // A single-source checkout must not materialize the other source.
  for(const [i,path] of ['code/main.cpp',shader].entries()){
    const name=sources[i].kind;
    const command=[process.execPath,'-e','const f=require("node:fs");require("node:assert")(f.statSync(process.argv[1]).size>0 && !f.existsSync(process.argv[2]))',path,sources[1-i].path];
    save(name+'.yml',{version:1,sources:[sources[i]],jobs:{check:{command}}});
    const p=await terminal(cli('pipeline',join(serverDir,name+'.yml')));
    assert.equal(p.plan.sources.length,1);
    result[name+'Only']=p.plan.sources[0].revision;
  }
  result.firstBuildMs=elapsed(begin);

  let shelf;
  async function review(version,expected,sha){
    const marker=join(depot.writer,'marker.txt');
    writeFileSync(marker,version===1?'draft':'two');
    const args=version===1?[]:['--update',String(shelf)];
    const submitted=depot.cli(depot.writer,'shelve',...args,'-m','review '+version);
    shelf??=submitted.shelf;
    assert.equal(submitted.version,version);
    if(!image) return; // Windows still exercises shelving and exact integration.
    const status=await until(()=>depot.cli(depot.writer,'checks',shelf+'@'+version).checks
      .find(c=>c.name===check && c.state===expected),90000);
    const p=cli('pipelines').find(p=>p.plan.sources[1]?.shelf?.version===version);
    assert.ok(p.plan.isolated && status.summary.includes(p.pipeline_id));
    assert.equal(p.plan.sources[0].revision,sha);
    assert.equal(p.plan.sources[1].shelf.id,shelf);
    return p;
  }
  depot.useShelfWriter();
  await review(1,'failure',broken);
  const start=()=>cli('--role','operator','start','tide');
  const failed=await terminal(start(),'failed');
  assert.equal(failed.plan.sources[0].revision,broken);
  assert.deepEqual(cli('channels','tide'),[]);
  const report=diagnose(failed.runs[0].run_id);
  const error=report.errors.find(e=>e.file?.endsWith('main.cpp') && e.line===1);
  assert.ok(error,JSON.stringify(report.errors)+' '+cli('logs',report.run_id).text.slice(-1500));
  assert.match(cli('logs',report.run_id).text,/UNKNOWN_VERSION/);
  result.diagnosis=error.tool;
  const fixed=commit('2');
  await review(2,'success',fixed);
  assert.deepEqual(cli('channels','tide'),[]);
  // Integrate the actual shelf in a separate workspace. Refuse a newer version.
  const merge=join(dir,'merge');
  const env={...process.env,LODE_TOKEN_FILE:join(dir,'depot','admin.token')};
  const integrate=(cwd,...args)=>JSON.parse(run('lode',['--json',...args],{cwd,env}));
  integrate(dir,'checkout',depot.url,merge);
  const applied=integrate(merge,'unshelve',String(shelf));
  assert.equal(applied.version,2);
  assert.equal(read(join(merge,'marker.txt')),'two');
  const revision=String(integrate(merge,'commit','-m','two').rev);
  const good=await terminal(start());
  result.gameMs=elapsed(begin);
  const runId=good.runs[0].run_id;
  assert.deepEqual(good.plan.sources.map(s=>s.revision),[fixed,revision]);
  const game=cli('game',runId);
  assert.equal(game.verdict,'passed');
  assert.equal(game.junit.passed,1);
  const qa=await assign(runId,game.build.sha256);
  assert.equal(qa.attempt_id,game.attempt_id);
  const record=metadata(good,game,qa);
  assert.equal(record.engine,'Tide 1.0');
  assert.equal(record.compiler,game.build.compiler);
  assert.equal(record.test_mode,null);
  assert.deepEqual(record.sources.map(s=>s.revision),[fixed,revision]);
  assert.ok(record.sources.every(s=>!('url' in s)));
  assert.equal(metadata(good,game,qa,'NullRHI').test_mode,'NullRHI');
  assert.throws(()=>metadata(good,game,{...qa,attempt_id:randomUUID()}));
  assert.throws(()=>metadata(good,game,{...qa,sha256:'0'.repeat(64)}));
  const download=out=>{
    const file=join(dir,out);
    cli('--role','reader','fetch',qa.id,'--out',file);
    assert.equal(hash(file),game.build.sha256);
  };
  download('qa.zip');
  function marker(archive,name) {
    const path=join(dir,name);
    mkdirSync(path);
    run(tool,['-E','tar','xf',archive,'assets/marker.txt'],{cwd:path});
    return read(join(path,'assets','marker.txt'));
  }
  assert.equal(marker(join(dir,'qa.zip'),'delivered'),'two');
  const credentials=()=>['reader','operator','admin','publisher'].map(name=>hash(join(serverDir,name+'.token')));
  const roles=credentials();
  if(baseline){
    const old=bin('smelter'),history=cli('pipelines'),channels=cli('channels','tide');
    await h.stop(worker);
    await h.stop(server);
    installation.switchVersion(candidate);
    assert.equal(run(bin('smelter'),['--version']),targetVersion);
    server=await h.startServer();
    assert.deepEqual(credentials(),roles);
    // The new server strips scheduler-only fields from old attempts on read.
    if(legacy) for (const {runs} of history) for (const {capabilities:c} of runs) {
      if (c) {
        c.cache=[];
        delete c.extension_wire;
        delete c.extensions;
      }
    }
    // The extra project label is presentation metadata, absent on 1.3.0.
    const upgraded=cli('pipelines');
    for (const p of upgraded) {
      const expected=[good.pipeline_id,failed.pipeline_id].includes(p.pipeline_id)?'tide':undefined;
      assert.equal(p.project,expected);
      for(const row of p.runs) assert.equal(row.project,expected);
    }
    const legacyShape=items=>!legacy?items:items.map(({project,runs,...p})=>({...p,runs:runs.map(({project,...r})=>r)}));
    assert.deepEqual(legacyShape(upgraded),history);
    assert.deepEqual(legacyShape(JSON.parse(run(old,['--data-dir',serverDir,'--server',serverUrl,'--json','pipelines']))),history);
    assert.deepEqual(cli('channels','tide'),channels);
    download('upgraded.zip');
    worker=h.startAgent('trusted');
    result.upgraded=true;
  }
  assert.notEqual(commit('3'),fixed);
  writeFileSync(join(merge,'marker.txt'),'three');
  assert.notEqual(String(integrate(merge,'commit','-m','three').rev),revision);
  const replay=await terminal(cli('retry',good.pipeline_id));
  assert.deepEqual(replay.plan,good.plan);
  const retryId=replay.runs[0].run_id;
  assert.notEqual(retryId,runId);
  assert.equal(cli('game',retryId).verdict,'passed');
  const again=join(dir,'retry.zip');
  cli('download',retryId,'Tide.zip','--out',again);
  assert.equal(marker(again,'replayed'),'two');
  assert.equal(cli('channels','tide').find(r=>r.active && r.channel==='qa').id,qa.id);
  download('still-qa.zip');
  const logs=cli('logs',runId);
  const before=read(join(serverDir,'reader.token'));
  if(isolated) await h.stop(isolated);
  await h.stop(worker);
  await h.stop(server);
  if(baseline) {
    installation.switchVersion();
    assert.equal(run(bin('smelter'),['--version']),previousVersion);
    server=await h.startServer();
    assert.deepEqual(credentials(),roles);
    assert.equal(replay.project,'tide');
    if(legacy) delete replay.project;
    for(const row of replay.runs) {
      assert.equal(row.project,'tide');
      if(legacy) delete row.project;
    }
    assert.deepEqual(cli('details',replay.pipeline_id),replay);
    assert.equal(cli('channels','tide').find(r=>r.active && r.channel==='qa').id,qa.id);
    download('rolled-back.zip');
    worker=h.startAgent('trusted');
    const id=cli('run','--',process.execPath,'--version').run_id;
    await until(()=>cli('status',id).status==='succeeded');
    await h.stop(worker);
    await h.stop(server);
    result.rolledBack=true;
  }
  const snapshot=join(dir,'snapshot');
  const backup=cli('backup','--out',snapshot);
  renameSync(serverDir,join(dir,'original'));
  cli('restore','--from',snapshot,'--sha256',backup.sha256);
  assert.notEqual(read(join(serverDir,'reader.token')),before);
  await h.startServer();
  assert.deepEqual(cli('logs',runId),logs);
  assert.deepEqual(cli('game',runId),game);
  assert.deepEqual(diagnose(failed.runs[0].run_id),report);
  download('restored.zip');
  console.log('M6_ACCEPT '+JSON.stringify({...result,git:fixed,lode:revision,qa:game.build.sha256,
    replay:hash(again),elapsedMs:elapsed(begin)}));
} finally {
  try { await depot?.cleanup(); } finally { await h.cleanup(); }
}
