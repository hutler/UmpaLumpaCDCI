// Real HTTPS worker, F14 pipe, cold WAL, offline tools. No external PSina or publication.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {createHash,randomUUID} from 'node:crypto';
import {copyFileSync,existsSync,mkdirSync,readFileSync,readdirSync,statSync,unlinkSync,writeFileSync} from 'node:fs';
import {request} from 'node:https';
import {dirname,join,resolve} from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {openSmelterHost} from '../scripts/psina-host.mjs';
import {setup,until} from './harness.mjs';
import {installed} from './fixtures/installed.mjs';

const hash=file=>createHash('sha256').update(readFileSync(file)).digest('hex');
const fingerprint=dir=>readdirSync(dir,{recursive:true}).sort().map(name=>{
  const file=join(dir,name);
  return [name,statSync(file).isFile()?hash(file):null];
});
const run=(bin,...args)=>spawnSync(bin,args,{encoding:'utf8',timeout:15000,windowsHide:true});
const local='127.0.0.1:0';
const roles=['admin','reader','operator','publisher'];
const identity={installation:'test',local_id:'operator',project:'normal'};
const subject=randomUUID();
const link={...identity,op:'link',subject};
const change=mode=>({op:'mode',mode,installation:identity.installation,pilot:mode==='pilot'?['operator']:[]});
const command=(host,body)=>host.call({...identity,...body,kind:'human',actor:subject,deadline:Date.now()+4500});

async function hostAt(h,body,bin=h.bin('smelter')) {
  const host=await openSmelterHost(bin,h.serverDir);
  try {return await body(host);} finally {await host.close();}
}

function dbAt(h,body) {
  const db=new DatabaseSync(join(h.serverDir,'smelter.db'));
  try {return body(db);} finally {db.close();}
}

function doctor(h,mode,floor,address=local) {
  const args=['--data-dir',h.serverDir,'doctor','--listen',address];
  const before=fingerprint(h.serverDir);
  const text=run(h.bin('smelter'),...args);
  const report=run(h.bin('smelter'),'--json',...args);
  assert.deepEqual(fingerprint(h.serverDir),before);
  for(const name of roles) {
    const file=join(h.serverDir,name+'.token');
    if(existsSync(file))assert.ok(!(text.stdout+report.stdout).includes(readFileSync(file,'utf8').trim()));
  }
  assert.ok(!(text.stdout+report.stdout).includes(subject));
  const result=JSON.parse(report.stdout);
  assert.equal(result.version,1);
  const checks=Object.fromEntries(result.checks.map(check=>[check.name,check]));
  const managed=['pilot','managed'].includes(mode);
  const restricted=mode==='linked_standalone' && address!==local;
  const valid=!['invalid_schema','legacy_psina'].includes(mode);
  const ok=valid && !managed && !restricted;
  assert.equal(result.ok,ok,report.stdout);
  assert.equal(report.status,ok?0:1,report.stderr);
  assert.equal(text.status,report.status,text.stderr);
  const {database,listen}=checks;
  assert.equal(database.maintenance_allowed,mode==='standalone');
  if(!valid) {
    assert.equal(database.code,mode);
    return;
  }
  assert.equal(database.mode,mode);
  assert.equal(database.schema,floor+(managed?1000:0));
  assert.equal(database.base_schema,floor);
  assert.equal(database.code,managed?'psina_host_required':mode==='standalone'?'ok':mode);
  assert.equal(listen.code,managed?'psina_host_required':restricted?'psina_loopback_required':'ok');
  assert.ok(text.stdout.includes('mode='+mode) && text.stdout.includes('base_schema='+floor),text.stdout);
}

function denied(h,...args) {
  const before=fingerprint(h.serverDir);
  const names=readdirSync(h.dir);
  const result=spawnSync(h.bin('smelter'),args[0]==='psina-stdio'?args:['--json',...args],{
    encoding:'utf8',timeout:15000,windowsHide:true,
    env:{...process.env,TMPDIR:h.dir,TMP:h.dir,TEMP:h.dir},
  });
  assert.equal(result.status,1,result.stderr);
  assert.match(result.stderr,/PSina/);
  assert.doesNotMatch(result.stderr,/size limit/);
  assert.deepEqual(fingerprint(h.serverDir),before);
  assert.deepEqual(readdirSync(h.dir),names);
  return result.stdout;
}

function restricted(h) {
  const args=['--data-dir',h.serverDir];
  const backup=['backup','--out',join(h.dir,'denied')];
  for(const action of [backup,[...backup,'--max-bytes','1'],['rotate-tokens','--confirm'],['artifact-storage']]) {
    const json=JSON.parse(denied(h,...args,...action));
    assert.equal(json.ok,false);
    assert.equal(json.code,'psina_maintenance_required');
  }
}

// A valid digest is insufficient for restoring a linked database.
function restoreRefused(h) {
  const from=join(h.dir,'linked');
  const data=join(from,'data');
  mkdirSync(data,{recursive:true});
  const inventory={};
  for(const name of ['admin.token','cert.pem','key.pem','smelter.db']) {
    const file=join(data,name);
    copyFileSync(join(h.serverDir,name),file);
    inventory[name]={sha256:hash(file),size:statSync(file).size};
  }
  const manifest=join(from,'manifest.json');
  writeFileSync(manifest,JSON.stringify([1,inventory]));
  const before=fingerprint(from);
  const result=denied(h,'--data-dir',join(h.dir,'restored'),'restore','--from',from,'--sha256',hash(manifest));
  assert.equal(JSON.parse(result).code,'psina_maintenance_required');
  assert.deepEqual(fingerprint(from),before);
}

async function refusedWorker(h,key,invite=false) {
  const route=invite?'register':'agent';
  return new Promise((resolve,reject)=>{
    const req=request(h.serverUrl+'/api/v1/'+route,{
      ca:readFileSync(join(h.serverDir,'cert.pem')),agent:false,
      method:invite?'POST':'GET',
      headers:invite?{'Content-Type':'application/json'}:{
        authorization:'Bearer '+key,upgrade:'websocket',connection:'upgrade',
        'sec-websocket-version':'13','sec-websocket-key':'dGhlIHNhbXBsZSBub25jZQ=='},
    },res=>{res.resume();resolve(res.statusCode);});
    req.on('upgrade',(_,socket)=>{socket.destroy();reject(Error('worker unexpectedly connected'));});
    req.on('error',reject);
    req.setTimeout(5000,()=>req.destroy(Error('timeout')));
    req.end(invite?JSON.stringify({token:key}):undefined);
  });
}

async function exercise(mode,floor,previous) {
  const h=await setup();
  const {cli,serverDir,dir}=h;
  const binary=previous??h.bin('smelter');
  const file=name=>join(serverDir,name);
  const keys=()=>roles.map(name=>hash(file(name+'.token')));
  const marker=join(dir,'unexpected-execution');
  const plan={version:1,jobs:{
    build:{command:[process.execPath,'-e','require("node:fs").writeFileSync(process.argv[1],"bad")',marker],safe_retry:true},
    verify:{command:[process.execPath,'--version'],needs:['build']},
  }};
  try {
    writeFileSync(file('projects.json'),JSON.stringify({projects:['normal','_local'].map(name=>({name,file:name+'.yml'}))}));
    writeFileSync(file('normal.yml'),JSON.stringify(plan));
    writeFileSync(file('_local.yml'),JSON.stringify(plan));
    let server=await h.startServer(binary);
    const old=h.startAgent();
    const credentials=join(h.agentDir,'agent.json');
    await until(()=>existsSync(credentials));
    await h.stop(old);
    const worker=JSON.parse(readFileSync(credentials)).token;
    const pending=join(dir,'enroll.token');
    cli('token','--out',pending);
    const invite=readFileSync(pending,'utf8').trim();
    const ordinary=cli('run','--',process.execPath,'--version').run_id;
    await h.stop(server);
    if(floor===10)dbAt(h,db=>db.exec('PRAGMA user_version=10'));
    const original=keys();
    doctor(h,'standalone',floor);
    assert.equal(cli('backup','--out',join(dir,'before')).schema,floor);
    if(!previous) {
      await hostAt(h,host=>assert.rejects(host.call({...link,project:'_local'}),{code:'denied'}));
      doctor(h,'standalone',floor);
    }
    await hostAt(h,host=>host.call(link),binary);
    doctor(h,'linked_standalone',floor);
    doctor(h,'linked_standalone',floor,'0.0.0.0:0');
    restricted(h);
    dbAt(h,db=>{
      assert.equal(db.prepare('SELECT count(*) n FROM enrollments').get().n,1);
      assert.equal(db.prepare("SELECT count(*) n FROM agents WHERE digest NOT LIKE 'revoked:%'").get().n,1);
    });
    const first={op:'start',request_id:randomUUID()};
    const retry={op:'retry',request_id:randomUUID()};
    let managedWorker;
    const jobs=await hostAt(h,async host=>{
      if(previous)assert.equal(host.version,'1.4.0');
      await host.call(change(mode));
      if(mode==='managed')managedWorker=(await host.call({op:'register-worker'})).token;
      const a=await command(host,first);
      await command(host,{op:'cancel',run:a.run});
      retry.pipeline=a.pipeline;
      return [a,await command(host,retry),await command(host,{op:'start',request_id:randomUUID()})];
    },binary);
    doctor(h,mode,floor);
    denied(h,'--data-dir',serverDir,'serve','--listen',local);
    restricted(h);
    if(!previous) {
      // Fail after rotation but before committing the mode and worker changes.
      dbAt(h,db=>db.exec("CREATE TRIGGER interrupt_return BEFORE UPDATE ON psina_state BEGIN SELECT RAISE(ABORT,'interrupt'); END"));
      await hostAt(h,host=>assert.rejects(host.call(change('standalone')),{code:'denied'}));
      doctor(h,mode,floor);
      dbAt(h,db=>{
        assert.equal(db.prepare("SELECT count(*) n FROM runs WHERE status='queued' AND pipeline_id IN (SELECT pipeline_id FROM psina_jobs)").get().n,4);
        assert.equal(db.prepare('SELECT count(*) n FROM enrollments').get().n,1);
        db.exec('DROP TRIGGER interrupt_return');
      });
    }
    const before=keys();
    await hostAt(h,host=>host.call(change('standalone')),binary);
    keys().forEach((value,i)=>assert.ok(value!==before[i] && value!==original[i]));
    doctor(h,'linked_standalone',floor);
    const interrupted=previous && jobs[2].run;
    if(previous)dbAt(h,db=>{
      assert.equal(db.prepare("SELECT count(*) n FROM runs WHERE status='queued' AND pipeline_id IN (SELECT pipeline_id FROM psina_jobs)").get().n,4);
      // Simulate one already claimed step on 1.4.0 at the instant of a crash.
      db.prepare("UPDATE runs SET status='running',attempt_id=?,agent_id=(SELECT id FROM agents LIMIT 1) WHERE run_id=?")
        .run(randomUUID(),interrupted);
    });
    server=await h.startServer();
    assert.equal(await refusedWorker(h,worker),401);
    if(managedWorker)assert.equal(await refusedWorker(h,managedWorker),401);
    assert.equal(await refusedWorker(h,invite,true),401);
    assert.equal(cli('status',ordinary).status,'queued');
    const fresh=h.startAgent('fresh');
    await until(()=>cli('status',ordinary).status==='succeeded');
    for(const job of jobs.slice(1)) {
      const runs=cli('details',job.pipeline).runs;
      assert.equal(runs.length,2);
      for(const row of runs) {
        assert.equal(row.status,row.run_id===interrupted?'lost':'cancelled');
        assert.match(row.reason,/PSina/);
        assert.equal(row.attempt_id!==null,row.run_id===interrupted);
      }
    }
    assert.ok(!existsSync(marker));
    await h.stop(fresh);
    await h.stop(server);
    await hostAt(h,host=>host.call(change('standalone')));
    server=await h.startServer();
    const later=cli('run','--',process.execPath,'--version').run_id;
    const restarted=h.startAgent('fresh');
    await until(()=>cli('status',later).status==='succeeded');
    await h.stop(restarted);
    await h.stop(server);
    await hostAt(h,async host=>{
      await host.call(change(mode));
      assert.deepEqual(await command(host,retry),jobs[1]);
      await host.call(change('standalone'));
    });
    dbAt(h,db=>{
      assert.equal(db.prepare('SELECT count(*) n FROM psina_jobs').get().n,3);
      assert.equal(db.prepare("SELECT count(*) n FROM runs WHERE status='queued'").get().n,0);
    });
    restoreRefused(h);
    console.log('PSina queue, worker revocation and mode diagnostics passed',mode,floor,previous?'upgrade from 1.4.0':'current');
  } finally {await h.cleanup();}
}

async function coldWal(prior) {
  const h=await setup(prior ? options=>{
    const install=installed({...options,dirBin:prior,upgrade:true});
    install.switchVersion(options.dirBin);
    return install;
  }:undefined);
  const {serverDir,bin}=h;
  const path=join(serverDir,'smelter.db');
  let db;
  try {
    const server=await h.startServer();
    const busy=run(bin('smelter'),'--data-dir',serverDir,'--json','doctor','--listen',local);
    assert.equal(busy.status,1);
    assert.ok(JSON.parse(busy.stdout).checks.some(c=>c.code==='data_in_use'));
    await h.stop(server);
    for(const role of ['operator','publisher'])unlinkSync(join(serverDir,role+'.token'));
    mkdirSync(join(serverDir,'artifacts'),{recursive:true});
    writeFileSync(join(serverDir,'artifacts','large'),Buffer.alloc(2*1024*1024));
    db=new DatabaseSync(path);
    db.exec(`PRAGMA user_version=10; PRAGMA wal_checkpoint(TRUNCATE);
      CREATE TABLE psina_state(id INTEGER PRIMARY KEY,installation TEXT,mode TEXT,pilot TEXT);
      INSERT INTO psina_state VALUES(1,'old','managed','[]');
      CREATE TABLE psina_links(local_id TEXT);
      CREATE TABLE psina_jobs(request_id TEXT)`);
    assert.equal(readFileSync(path).readUInt32BE(60),10);
    assert.ok(statSync(path+'-wal').size>0);
    for(const state of ['legacy_psina','invalid_schema']) {
      if(state==='invalid_schema')db.exec('DROP TABLE psina_jobs');
      doctor(h,state);
      denied(h,'psina-stdio',serverDir);
      denied(h,'--data-dir',serverDir,'serve','--listen',local);
      restricted(h);
      for(const role of ['operator','publisher'])assert.ok(!existsSync(join(serverDir,role+'.token')));
      if(prior) {
        const root=dirname(serverDir);
        const before=fingerprint(root);
        const failed=run(bin('smelter-setup'),'rollback',root);
        assert.equal(failed.status,1,failed.stderr);
        assert.match(failed.stderr,/PSina/);
        assert.deepEqual(fingerprint(root),before);
      }
    }
    console.log('Offline PSina guard passed with missing credentials and WAL-only markers');
  } finally {db?.close();await h.cleanup();}
}

await exercise('pilot',9);
await exercise('managed',10);
const prior=process.env.SMELTER_V140 && resolve(process.env.SMELTER_V140);
if(prior) {
  await exercise('managed',9,join(prior,process.platform==='win32'?'smelter.exe':'smelter'));
}
await coldWal(prior);
