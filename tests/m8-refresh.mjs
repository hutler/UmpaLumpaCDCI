// One connected agent throughout. Exercise changes both before and after the
// idle heartbeat, including exact retries from each side of a rollback.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {mkdirSync, readFileSync, renameSync, writeFileSync} from 'node:fs';
import {request} from 'node:https';
import {join} from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {setup, until} from './harness.mjs';
import {registry} from './fixtures/registry.mjs';

const h=await setup();
const {dir,agentDir,serverDir,serverUrl,cli}=h;
const path=join(agentDir,'extensions.json');
const change=(data,...args)=>execFileSync(h.bin('smelter'),
  ['--data-dir',data,'extension',...args,'--confirm'],{cwd:dir,windowsHide:true,timeout:30000});
function replace(contents) {
  writeFileSync(path+'.new',contents);
  renameSync(path+'.new',path);
}
function start() {
  return new Promise((resolve,reject)=>{
    request(serverUrl+'/api/v1/projects/game/start',{method:'POST',
      ca:readFileSync(join(serverDir,'cert.pem')), headers:{'Content-Type':'application/json',
        authorization:'Bearer '+readFileSync(join(serverDir,'admin.token'),'utf8').trim()}},res=>{
      let text='';
      res.setEncoding('utf8');
      res.on('data',s=>text+=s);
      res.on('end',()=>{
        try {
          assert.equal(res.statusCode,200,text);
          resolve(JSON.parse(text));
        } catch(e) { reject(e); }
      });
    }).on('error',reject).end('{}');
  });
}
async function done(p) {
  const result=await until(()=>{
    const value=cli('details',p.pipeline_id);
    return ['failed','lost','cancelled','succeeded'].includes(value.status) && value;
  },60000);
  assert.equal(result.status,'succeeded',JSON.stringify(result.runs));
  assert.equal(result.runs.length,1);
  assert.equal(result.runs[0].capabilities.extension_registry,undefined);
  assert.equal(result.runs[0].capabilities.extensions,undefined);
}
async function waiting(p) {
  await until(()=>cli('queue').waiting.find(w=>w.run_id===p.runs[0].run_id && w.reasons.includes('extension')));
  const [run]=cli('details',p.pipeline_id).runs;
  assert.equal(run.status,'queued');
  assert.ok(!run.attempt_id);
}
let db;
async function reported(status,count) {
  const digest=createHash('sha256').update(readFileSync(path)).digest('hex');
  const q=db.prepare('SELECT capabilities FROM agents WHERE capabilities IS NOT NULL');
  await until(()=>{
    const info=JSON.parse(q.get()?.capabilities ?? '{}');
    return info.extension_registry?.status===status &&
      info.extension_registry.revision===(status==='invalid'?'':digest) &&
      (info.extensions?.length ?? 0)===count;
  },30000);
}
try {
  const project=join(serverDir,'game.yml');
  const plain={version:1,jobs:{probe:{command:[process.execPath,'--version']}}};
  const source={...plain,sources:[{kind:'extension',extension:'example.source',url:'demo',path:'assets'}]};
  writeFileSync(join(serverDir,'projects.json'),JSON.stringify({projects:[{name:'game',file:'game.yml'}]}));
  writeFileSync(project,JSON.stringify(source));
  for (const data of [serverDir,agentDir]) {
    const root=join(data,'extension-sources','demo');
    for (const name of ['refs','v1']) mkdirSync(join(root,name),{recursive:true});
    writeFileSync(join(root,'refs','main'),'v1\n');
    writeFileSync(join(root,'v1','asset'),'sample');
    writeFileSync(join(data,'extensions.json'),registry('source',1));
  }
  await h.startServer();
  const agent=h.startAgent();
  db=new DatabaseSync(join(serverDir,'smelter.db'),{readOnly:true});
  await reported('ready',1);
  change(agentDir,'disable','example.source');
  const first=await start();
  await waiting(first);
  change(agentDir,'enable','example.source');
  await done(first);

  const update=JSON.parse(registry('source',2))['example.source'].current;
  const manifest=join(dir,'manifest.json'), module=join(dir,'source.js');
  writeFileSync(manifest,JSON.stringify(update.manifest));
  writeFileSync(module,update.module);
  const upgrade=data=>change(data,'update','--manifest',manifest,'--module',module,
    '--sha256',update.manifest.identity.sha256);
  upgrade(serverDir);
  const next=await start();
  assert.equal(next.plan.sources[0].pin.version,'1.0.1');
  await waiting(next);
  upgrade(agentDir);
  await done(next);
  await done(cli('retry',first.pipeline_id));
  for (const data of [agentDir,serverDir]) change(data,'rollback','example.source');
  await reported('ready',2);
  await done(cli('retry',next.pipeline_id));
  const valid=readFileSync(path);
  for (const [bytes,status] of [['{bad','invalid'],[registry('source',8200),'too_large']]) {
    replace(bytes);
    await reported(status,0);
    const blocked=await start();
    await waiting(blocked);
    writeFileSync(project,JSON.stringify(plain));
    await done(await start());
    writeFileSync(project,JSON.stringify(source));
    replace(valid);
    await done(blocked);
  }
  assert.equal(agent.exitCode,null);
  if (process.env.SMELTER_OLD_AGENT) {
    await h.stop(agent);
    await until(()=>!db.prepare('SELECT 1 FROM agents WHERE capabilities IS NOT NULL').get());
    const old=h.startAgent(undefined,[],process.env.SMELTER_OLD_AGENT);
    await done(await start());
    const info=JSON.parse(db.prepare('SELECT capabilities FROM agents WHERE capabilities IS NOT NULL').get().capabilities);
    assert.equal(info.extension_registry,undefined);
    assert.equal(info.extensions.length,2);
    assert.equal(old.exitCode,null);
    console.log('Legacy agent executed an M7 source with no registry handshake');
  }
  console.log('M8 registry refresh, exact retries, invalid and oversized inventories OK');
} finally {
  db?.close();
  await h.cleanup();
}
