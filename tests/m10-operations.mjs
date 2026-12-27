// Headless, disposable installation. Only the trusted pipe is exercised here.
// No PSina network service, real worker credentials or external publication.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {randomUUID,createHash,generateKeyPairSync,sign} from 'node:crypto';
import {copyFileSync,existsSync,mkdirSync,readFileSync,readdirSync,renameSync,writeFileSync} from 'node:fs';
import {basename,join} from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {openSmelterHost} from '../scripts/psina-host.mjs';
import {inspectM10,syncM10} from '../scripts/m10-mode.mjs';
import {setup} from './harness.mjs';

const identity={installation:'test',local_id:'operator',project:'normal'};
const {installation}=identity;
const link={...identity,op:'link',subject:randomUUID()};
const proof=(mode,sequence)=>({installation,mode,pilot:mode==='pilot'?['operator']:[],sequence,
  last_ack:sequence,generation:1,inventory_id:randomUUID(),capability:'smelter.m10.v1',
  local_confirmed:true,owner_confirmed:true});
const hash=file=>createHash('sha256').update(readFileSync(file)).digest('hex');
const payload=Buffer.from('QA package fixture');
const digest=createHash('sha256').update(payload).digest('hex');
const acceleration=JSON.stringify({started:true,fallback:false,duration_ms:50,local:2,remote:1,retried:0,cached:1,incomplete:false});
function history(data,floor) {
  const run=randomUUID(),attempt=randomUUID(),job=randomUUID();
  mkdirSync(join(data,'artifacts'),{recursive:true});
  writeFileSync(join(data,'artifacts',digest),payload);
  writeFileSync(join(data,'logs',run+'.log'),'completed');
  dbAt(data,d=>{
    if(floor===10)d.exec('PRAGMA user_version=10');
    const config=JSON.stringify({provider:'uba',profile:'build',mode:'required'});
    d.prepare("INSERT INTO runs (run_id,job_id,attempt_id,command,created_at,status,accelerator,acceleration) VALUES(?,?,?,'[]',0,'succeeded',?,?)")
      .run(run,job,attempt,floor===10?config:null,floor===10?acceleration:null);
    d.prepare("INSERT INTO artifacts VALUES (?,?,?,'qa.zip',?,?)").run(run,job,attempt,digest,payload.length);
  });
}
const denied={code:'denied'};
function run(bin,ok,...args) {
  const cmd=spawnSync(bin,args,{encoding:'utf8',timeout:15000,windowsHide:true});
  assert.equal(cmd.status,ok?0:1,cmd.stderr || cmd.stdout || String(cmd.error));
  return cmd.stdout.trim();
}
function dbAt(data,fn) {
  const db=new DatabaseSync(join(data,'smelter.db'));
  try {return fn(db);} finally {db.close();}
}
async function hostAt(h,body,data=h.serverDir) {
  const host=await openSmelterHost(h.bin('smelter'),data);
  try {return await body(host);} finally {await host.close();}
}
async function snapshot(h,floor,mode,original) {
  const name=mode+'-'+floor;
  const out=join(h.dir,name);
  const target=out+'-restored';
  const restore=(ok,sha)=>run(h.bin('smelter'),ok,'--json','--data-dir',target,
    'restore','--psina','--from',out,'--sha256',sha);
  assert.throws(()=>h.cli('backup','--psina','--out',out,'--max-bytes','1'));
  assert.ok(!existsSync(out));
  const before=hash(join(h.serverDir,'smelter.db'));
  const {sha256,schema}=h.cli('backup','--psina','--out',out);
  assert.equal(schema,original?.schema??floor);
  assert.equal(hash(join(h.serverDir,'smelter.db')),before);
  restore(false,'0'.repeat(64));
  assert.ok(!existsSync(target));
  const result=JSON.parse(restore(true,sha256));
  restore(false,sha256);
  assert.equal(hash(join(target,'artifacts',digest)),digest);
  assert.equal(dbAt(target,d=>d.prepare('SELECT acceleration FROM runs JOIN artifacts USING(run_id,attempt_id) WHERE sha256=?').get(digest).acceleration),floor===10?acceleration:null);
  assert.equal(result.ready,false);
  for(const name of ['admin.token','reader.token','cert.pem','key.pem']) {
    assert.notEqual(hash(join(h.serverDir,name)),hash(join(target,name)));
  }
  run(h.bin('smelter'),false,'--data-dir',target,'serve','--listen','127.0.0.1:0');
  await hostAt(h,async host=>{
    const current=await inspectM10(host,installation);
    assert.equal(current.phase,'recovery');
    assert.equal(current.schema,2000+floor);
    assert.equal(current.recovery_id,result.recovery_id);
    assert.equal(current.mode,mode);
    const fresh={...(original?.proof??proof(mode,1)),recovery_id:result.recovery_id};
    await assert.rejects(syncM10(host,fresh),denied);
    fresh.recovery_verified=true;
    await assert.rejects(syncM10(host,{...fresh,installation:'other'}),denied);
    await assert.rejects(syncM10(host,{...fresh,recovery_id:randomUUID()}),denied);
    assert.equal((await syncM10(host,fresh)).ready,true);
  },target);
}
async function exercise(floor) {
  const h=await setup();
  const {serverDir,cli}=h;
  const db=fn=>dbAt(serverDir,fn);
  try {
    writeFileSync(join(serverDir,'projects.json'),JSON.stringify({projects:[{name:'normal',file:'normal.yml'}]}));
    writeFileSync(join(serverDir,'normal.yml'),JSON.stringify({version:1,jobs:{build:{command:[process.execPath,'--version']}}}));
    const server=await h.startServer();
    const ordinary=cli('run','--',process.execPath,'--version').run_id;
    cli('token','--out',join(h.dir,'invite'));
    await h.stop(server);
    history(serverDir,floor);
    await hostAt(h,host=>host.call(link));
    await snapshot(h,floor,'standalone');
    const pilot=proof('pilot',1);
    const managed=proof('managed',2);
    const local=proof('standalone',4);
    const start={...identity,kind:'human',actor:link.subject,op:'start',request_id:randomUUID()};
    const submit=host=>host.call({...start,deadline:Date.now()+4500});
    await hostAt(h,async host=>{
      assert.throws(()=>cli('backup','--psina','--out',join(h.dir,'busy')));
      const current=await inspectM10(host,installation);
      assert.equal(current.report.invitations,1);
      assert.ok(current.report.runs.some(row=>row.run_id===ordinary && row.source==='local'));
      for(const invalid of [managed,{...pilot,report_hash:'stale'},{...pilot,owner_confirmed:false},
        {...pilot,local_confirmed:false},{...pilot,captured_at:Date.now()-400000}]) {
        await assert.rejects(syncM10(host,invalid),denied);
      }
      const result=await host.call({...pilot,op:'m10-prepare',report_hash:current.report_hash});
      assert.equal(result.phase,'prepared');
      await assert.rejects(host.call({...pilot,op:'mode'}),denied);
    });
    await hostAt(h,async host=>{
      assert.equal((await inspectM10(host,installation)).phase,'prepared');
      const committed=await syncM10(host,{...pilot,last_ack:0});
      assert.equal(committed.phase,'committed');
      assert.equal(committed.ready,false);
      await assert.rejects(submit(host),denied);
    });
    let job;
    await hostAt(h,async host=>{
      const result=await syncM10(host,pilot);
      assert.equal(result.ready,true);
      assert.equal(result.report.invitations,0);
      assert.equal(result.schema,2000+floor);
      job=await submit(host);
      assert.deepEqual(await submit(host),job);
      assert.ok((await inspectM10(host,installation)).report.runs.some(row=>row.run_id===job.run && row.source==='psina'));
      await syncM10(host,managed);
      await host.call({...identity,subject:link.subject,project_id:'project',op:'m10-membership'});
      await assert.rejects(host.call({op:'register-worker'}),denied);
      await assert.rejects(syncM10(host,pilot),denied);
    });
    assert.equal(db(d=>d.prepare('SELECT status FROM runs WHERE run_id=?').get(job.run)).status,'cancelled');
    await snapshot(h,floor,'managed',{proof:managed,schema:floor+2000});
    const orphan=createHash('sha256').update('unused').digest('hex');
    writeFileSync(join(serverDir,'artifacts',orphan),'unused');
    const {plan_id}=cli('artifact-storage','--psina');
    assert.throws(()=>cli('artifact-storage','--psina','--apply','--expect-plan','stale'));
    assert.equal(cli('artifact-storage','--psina','--apply','--expect-plan',plan_id).removed_files,1);
    assert.equal(hash(join(serverDir,'artifacts',digest)),digest);
    assert.equal(cli('rotate-tokens','--psina','--confirm').roles,4);
    const pending=randomUUID();
    db(d=>d.prepare("INSERT INTO m10_delivery VALUES(?,?,?,'{}','sending',NULL)").run(pending,randomUUID(),'test'));
    const locked=cli('artifact-storage','--psina');
    assert.throws(()=>cli('artifact-storage','--psina','--apply','--expect-plan',locked.plan_id));
    const key=()=>hash(join(serverDir,'admin.token'));
    const before=key();
    await hostAt(h,async host=>{
      assert.equal((await inspectM10(host,installation)).ready,false);
      assert.deepEqual((await inspectM10(host,installation)).report.managed_deliveries,[pending]);
      await assert.rejects(submit(host),denied);
      await syncM10(host,{...managed,sequence:3,last_ack:3,generation:2});
      await assert.rejects(syncM10(host,managed),denied);
      local.generation=2;
      await syncM10(host,local);
      const after=key();
      assert.notEqual(after,before);
      await syncM10(host,local);
      assert.equal(key(),after);
    });
    assert.equal(db(d=>d.prepare('SELECT status FROM runs WHERE run_id=?').get(ordinary)).status,'queued');
    assert.equal(db(d=>d.prepare('SELECT count(*) n FROM psina_jobs').get()).n,1);
    assert.equal(db(d=>d.prepare('SELECT phase FROM m10_delivery WHERE request_id=?').get(pending)).phase,'uncertain');
    const resumed=await h.startServer();
    assert.equal(cli('status',ordinary).status,'queued');
    await h.stop(resumed);
    console.log('M10 transition, restart, backup and recovery passed',floor);
  } finally {await h.cleanup();}
}
for(const floor of [9,10])await exercise(floor);
async function imported(floor,mode) {
  const h=await setup();
  try {
    writeFileSync(join(h.serverDir,'projects.json'),JSON.stringify({projects:[{name:'normal',file:'normal.yml'}]}));
    writeFileSync(join(h.serverDir,'normal.yml'),JSON.stringify({version:1,jobs:{build:{command:[process.execPath,'--version']}}}));
    const server=await h.startServer();
    await h.stop(server);
    history(h.serverDir,floor);
    await hostAt(h,async host=>{
      await host.call(link);
      await host.call({...proof(mode,1),op:'mode'});
      await assert.rejects(syncM10(host,proof('pilot',2)),denied);
    });
    await snapshot(h,floor,mode,{schema:floor+1000});
    console.log('Offline linked F14 import passed',floor+1000);
  } finally {await h.cleanup();}
}

async function signed() {
  const h=await setup();
  const {bin,dir,serverDir}=h;
  const root=join(dir,'installed'),pkg=join(dir,'package'),setupExe=bin('smelter-setup');
  const data=join(root,'data'),file=join(root,'installation.json');
  const signer=join(import.meta.dirname,'../scripts/sign-release.mjs');
  const manifest=join(pkg,'release.json');
  const key=join(dir,'disposable-key');
  const control=(ok,command,...args)=>run(setupExe,ok,command,root,...args);
  const update=ok=>control(ok,'update','--package',pkg);
  const db=join(data,'smelter.db');
  try {
    mkdirSync(pkg);
    for(const name of ['smelter','smelter-agent','smelter-game','smelter-setup']) {
      copyFileSync(bin(name),join(pkg,basename(bin(name))));
    }
    run(process.execPath,true,signer,'keygen',key);
    run(process.execPath,true,signer,'sign-m10',key,pkg);
    const signed=JSON.parse(readFileSync(manifest));
    assert.equal(signed.format,2);
    const {publicKey,privateKey}=generateKeyPairSync('ed25519');
    const pub=Buffer.from(publicKey.export({format:'jwk'}).x,'base64url').toString('hex');
    const seal=(build,patch={})=>{
      const bytes=Buffer.from(JSON.stringify({...signed,build,...patch}));
      writeFileSync(manifest,bytes);
      writeFileSync(join(pkg,'release.sig'),sign(null,bytes,privateKey));
    };
    seal(1);
    control(true,'install','--component','server','--key',pub,'--package',pkg);
    const first=control(true,'path');
    writeFileSync(join(serverDir,'projects.json'),JSON.stringify({projects:[{name:'normal',file:'normal.yml'}]}));
    writeFileSync(join(serverDir,'normal.yml'),JSON.stringify({version:1,jobs:{build:{command:[process.execPath,'--version']}}}));
    const server=await h.startServer();
    await h.stop(server);
    await hostAt(h,async host=>{
      await host.call(link);
      await syncM10(host,proof('pilot',1));
      await syncM10(host,proof('managed',2));
    });
    renameSync(data,join(root,'unused-empty'));
    renameSync(serverDir,data);
    if(process.env.SMELTER_V140) {
      const old=name=>join(process.env.SMELTER_V140,basename(bin(name)));
      run(old('smelter-setup'),false,'path',root);
      run(old('smelter-setup'),false,'update',root,'--package',pkg);
      run(old('smelter'),false,'psina-stdio',data);
      assert.equal(control(true,'path'),first);
    }
    const before=()=>[hash(file),hash(db),hash(db+'-wal'),readdirSync(root).sort()];
    // A cold WAL is part of the actual catalogue. Inspect a private copy,
    // leaving the header, WAL and slot history untouched on every rejection.
    dbAt(data,d=>{
      d.exec("PRAGMA wal_checkpoint(TRUNCATE); UPDATE psina_control SET ready=0");
      seal(2);
      let state=before();
      update(false);
      assert.deepEqual(before(),state);
      d.exec('UPDATE psina_control SET ready=1');
      d.exec('CREATE TEMP TABLE saved AS SELECT * FROM m10_mode_log; DELETE FROM m10_mode_log');
      update(false);
      d.exec('INSERT INTO m10_mode_log SELECT * FROM saved');
      state=before();
      for(const patch of [{compatibility:undefined},{format:1,compatibility:undefined},
        {compatibility:{...signed.compatibility,journal:99}}]) {
        seal(2,patch);
        update(false);
        assert.deepEqual(before(),state);
      }
      seal(2);
      const script=join(pkg,'scripts','m10-mode.mjs');
      const original=readFileSync(script);
      writeFileSync(script,'tamper');
      update(false);
      assert.deepEqual(before(),state);
      writeFileSync(script,original);
      const old=readFileSync(file);
      update(true);
      const second=control(true,'path');
      assert.notEqual(first,second);
      // Simulate interruption between verified slot placement and activation.
      writeFileSync(file,old);
      update(true);
      assert.equal(control(true,'path'),second);
      control(true,'rollback');
      assert.equal(control(true,'path'),first);
      update(false);
      assert.deepEqual(before().slice(1,3),state.slice(1,3));
      const host=join(root,JSON.parse(readFileSync(file)).active,'scripts','m10-mode.mjs');
      writeFileSync(host,'tamper');
      control(false,'path');
      control(false,'rollback');
      writeFileSync(host,original);
      assert.equal(control(true,'path'),first);
    });
    console.log('Signed M10 compatibility, cold WAL, interrupted update and rollback passed');
  } finally {await h.cleanup();}
}

await imported(9,'pilot');
await imported(10,'managed');
await signed();
