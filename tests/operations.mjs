// Real HTTPS, an interrupted local "publish", and restoration into a new directory.
// No external publication, privileged mounts or host disk exhaustion required.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { request } from 'node:https';
import { join, resolve } from 'node:path';
import { setup, until } from './harness.mjs';
import { cmake } from './fixtures/probe.mjs';

const tool = cmake();
const scene = resolve(import.meta.dirname, '../examples/scene');
const exe = process.platform === 'win32' ? 'scene.exe' : 'scene';
const h = await setup();
const { bin, cli, serverDir, dir } = h;
const snapshot = join(dir, 'verified snapshot');
const digest = file => createHash('sha256').update(readFileSync(file)).digest('hex');
const save = (name, data) => writeFileSync(join(serverDir, name), JSON.stringify(data));
const roleKeys = () => ['admin','reader','operator','publisher'].map(name =>
  readFileSync(join(serverDir, name+'.token'), 'utf8').trim());
const workerKey = name => JSON.parse(readFileSync(join(dir,'agent-'+name,'agent.json'))).token;
const idleToken = name => {
  const path = join(dir, name+'.token');
  cli('token','--out',path);
  return readFileSync(path,'utf8').trim();
};

function api(path, key, body, upgrade = false) {
  return new Promise((resolve,reject) => {
    const req=request(h.serverUrl+'/api/v1/'+path,{
      method:body?'POST':'GET', ca:readFileSync(join(serverDir,'cert.pem')),agent:false,
      headers:{
        'Content-Type':'application/json', authorization:'Bearer '+key,
        ...(upgrade ? {upgrade:'websocket',connection:'upgrade','sec-websocket-version':'13',
          'sec-websocket-key':'dGhlIHNhbXBsZSBub25jZQ=='} : {}),
      },
    },res=>{
      let text='';
      res.setEncoding('utf8');
      res.on('data',chunk=>text+=chunk);
      res.on('end',()=>resolve({status:res.statusCode,text}));
    });
    req.on('upgrade',(_,socket)=>{socket.destroy();reject(Error('revoked worker authenticated'));});
    req.on('error',reject);
    req.setTimeout(15000,()=>req.destroy(Error('request timeout')));
    req.end(body ? JSON.stringify(body) : undefined);
  });
}

async function revoked(roles, agent, enrollment) {
  for (const key of roles) assert.equal((await api('access',key)).status,401);
  assert.equal((await api('agent',agent,null,true)).status,401);
  assert.equal((await api('register','unused',{token:enrollment})).status,401);
}

try {
  const asset = join(scene,'tide.hlsl');
  save('scene.json',{
    engine:'Tide',scene:'Cove',camera:'harbor',seed:42,time_ms:1000,settings:'640x360',warmup:5,
    assets:[{path:asset,sha256:digest(asset)}],toolchain_file:'out/toolchain.json',
    build:[[tool,'-S',scene,'-B','out','-DCMAKE_BUILD_TYPE=Release'],[tool,'--build','out','--config','Release']],
    game:['./'+exe,'pass','cpu'],package:exe,gpu:'software',driver:'software',timeout_secs:25,
  });
  save('projects.json',{projects:[{name:'tide',file:'tide.yml'}]});
  save('tide.yml',{version:1,jobs:{game:{
    command:[bin('smelter-game'),join(serverDir,'scene.json')],timeout_secs:180,
    artifacts:[exe,'game.jsonl','junit.xml','screen.png','crash.dmp'],
  }}});
  save('publishers.json',[]);
  save('events.json',{triggers:[]});
  let server = await h.startServer();
  assert.throws(()=>cli('backup','--out',snapshot),/already in use/);
  assert.throws(()=>cli('rotate-tokens','--confirm'),/already in use/);

  // The slot cannot create its log. It must lose this attempt before execution.
  const marker = join(dir,'must not run');
  const blocked = cli('run','--',process.execPath,'-e',
    'require("node:fs").writeFileSync(process.argv[1],"bad")',marker).run_id;
  mkdirSync(join(serverDir,'logs',blocked+'.log'));
  const worker = h.startAgent('ops');
  await until(()=>cli('status',blocked).status==='lost');
  assert.ok(!existsSync(marker));

  const id = cli('start','tide').runs[0].run_id;
  const game = await until(()=>{
    const r=cli('status',id);
    if (['lost','failed'].includes(r.status)) assert.fail(cli('logs',id).text.slice(-1200));
    return r.status==='succeeded' && r;
  },200000);
  const logs = cli('logs',id);
  assert.ok(logs.text.length);
  const report = cli('game',id);
  const oldKeys = roleKeys();
  const promoted = await api('channels',oldKeys[3],{
    project:'tide',channel:'qa',action:'assign',request_id:randomUUID(),expected_id:null,
    run_id:id,sha256:report.build.sha256,confirm:true,
  });
  assert.equal(promoted.status,200,promoted.text);
  const assignment = JSON.parse(promoted.text);
  const channels = cli('channels','tide');
  const outstanding = idleToken('outstanding');
  const previous = workerKey('ops');
  const publishFile = join(dir,'publish.yml');
  writeFileSync(publishFile,JSON.stringify({version:1,jobs:{upload:{publish:true,command:[
    process.execPath,'-e','console.log("started");setTimeout(()=>{},60000)',
  ]}}}));
  const publishing = cli('pipeline',publishFile);
  const active = publishing.runs[0].run_id;
  await until(()=>cli('logs',active).text.includes('started'));
  const pending = cli('run','--',process.execPath,'-v').run_id;
  await h.stop(server);
  await h.stop(worker);
  assert.throws(()=>cli('backup','--out',join(serverDir,'nested')),/inside source/);
  assert.throws(()=>cli('backup','--out',snapshot,'--max-bytes','64'),/limit exceeded/);
  assert.ok(!existsSync(snapshot));

  const snap = cli('backup','--out',snapshot);
  assert.equal(snap.sha256,digest(join(snapshot,'manifest.json')));
  assert.ok(snap.files>5 && snap.bytes>500);
  assert.throws(()=>cli('backup','--out',snapshot),/must be new/);
  const restore = (hash=snap.sha256)=>cli('restore','--from',snapshot,'--sha256',hash);
  const failure = (pattern, hash) => assert.throws(()=>restore(hash), err=>{
    const message = err.stderr.toString();
    assert.match(message,pattern);
    for (const secret of [dir,snapshot,serverDir,...oldKeys]) assert.ok(!message.includes(secret));
    return true;
  });
  failure(/restore: prepare destination[\s\S]*must be new/);
  renameSync(serverDir,join(dir,'old-server'));
  failure(/restore: wrong manifest SHA/,'0'.repeat(64));
  assert.ok(!existsSync(serverDir));
  const blob=join(snapshot,'data','artifacts',assignment.sha256);
  const bytes=readFileSync(blob);
  writeFileSync(blob,'damage');
  failure(/restore: backup files differ from manifest/);
  assert.ok(!existsSync(serverDir));
  writeFileSync(blob,bytes);
  const restored = restore();
  assert.equal(restored.stopped,2);
  assert.equal(restored.agents,1);
  assert.deepEqual(restored.disabled,['events.json','publishers.json']);
  server = await h.startServer();
  await revoked(oldKeys,previous,outstanding);
  assert.deepEqual(cli('status',id),game);
  assert.deepEqual(cli('logs',id),logs);
  assert.deepEqual(cli('game',id),report);
  assert.deepEqual(cli('channels','tide'),channels);
  assert.equal(cli('status',active).status,'lost');
  assert.equal(cli('status',pending).status,'cancelled');
  assert.throws(()=>cli('retry',publishing.pipeline_id),/409/);
  const out=join(dir,exe);
  cli('fetch',assignment.id,'--out',out);
  assert.equal(digest(out),report.build.sha256);
  const next = h.startAgent('recovered');
  const test = cli('run','--',process.execPath,'-v').run_id;
  await until(()=>cli('status',test).status==='succeeded');
  assert.equal(cli('details',publishing.pipeline_id).runs.length,1);
  const after = roleKeys();
  const agent = workerKey('recovered');
  const ticket = idleToken('before-rotation');
  await h.stop(next);
  await h.stop(server);
  assert.throws(()=>cli('rotate-tokens'),/requires --confirm/);
  const rotation=cli('rotate-tokens','--confirm');
  assert.equal(rotation.roles,4);
  assert.equal(rotation.agents,1);
  assert.equal(rotation.enrollments,1);
  server = await h.startServer();
  await revoked(after,agent,ticket);
  assert.deepEqual(cli('channels','tide'),channels);
  assert.deepEqual(cli('logs',id),logs);
  assert.equal(cli('status',blocked).status,'lost');
  assert.equal(cli('status',active).status,'lost');
  assert.ok(!existsSync(marker));

  // Repeat installation and restoration on the same history. Preserve each
  // disabled file, including the two left by the original restore.
  const keys = ['extensions.json','extension-resources.json','events.json','publishers.json','ai.json',
    'steam.json','destinations.json','deploy.json'];
  const previousFiles = new Map(restored.disabled.map(name =>
    [name+'.disabled', digest(join(serverDir,name+'.disabled'))]));
  const legacy = process.env.SMELTER_BACKUP_110;
  if (legacy) assert.equal(execFileSync(legacy,['--version'],{encoding:'utf8'}).trim(),'smelter 1.1.0');
  for (let cycle=0;cycle<3;cycle++) {
    const queued = cli('run','--',process.execPath,'-v').run_id;
    await h.stop(server);
    const pkg = JSON.parse(execFileSync(process.execPath,['sdk/package.mjs','report','example.report',
      '1.0.'+cycle,'sdk/examples/report.js',join(dir,'pkg-'+cycle)]));
    const snapshotCli = legacy && cycle===1
      ? (...args)=>JSON.parse(execFileSync(legacy,['--data-dir',serverDir,'--json',...args]))
      : cli;
    snapshotCli('extension','install','--manifest',pkg.manifest,'--module',pkg.module,'--sha256',pkg.sha256,'--confirm');
    for (const name of keys.slice(1)) save(name,{cycle});
    const backup = join(dir,'backup-'+cycle);
    const copy = snapshotCli('backup','--out',backup);
    assert.equal(copy.sha256,digest(join(backup,'manifest.json')));
    const old = join(dir,'before-'+cycle);
    renameSync(serverDir,old);
    const restoreArgs = ['restore','--from',backup,'--sha256',copy.sha256];
    const result = cli(...restoreArgs);
    assert.equal(result.stopped,1);
    assert.deepEqual(result.disabled,keys);
    assert.throws(()=>cli(...restoreArgs),/must be new/);
    for (const name of keys) {
      const n = cycle + Number(restored.disabled.includes(name));
      const disabled = name+'.disabled'+(n?'.'+n:'');
      assert.equal(result.disabled_files[name],disabled);
      assert.ok(!existsSync(join(serverDir,name)));
      previousFiles.set(disabled,digest(join(old,name)));
    }
    for (const [file,sha] of previousFiles) assert.equal(digest(join(serverDir,file)),sha);
    server = await h.startServer();
    assert.equal(cli('status',queued).status,'cancelled');
    assert.equal(cli('status',active).status,'lost');
    assert.deepEqual(cli('channels','tide'),channels);
  }
  await h.stop(server);
  mkdirSync(join(serverDir,'extensions.json'));
  const invalid = join(dir,'invalid-layout');
  assert.throws(()=>cli('backup','--out',invalid),/expected configuration file/);
  assert.ok(!existsSync(invalid));
  console.log('Offline recovery verified: WAL, log write failure, size budget, tamper detection, QA SHA-256, token revocation and no retry');
} finally {
  await h.cleanup();
}
