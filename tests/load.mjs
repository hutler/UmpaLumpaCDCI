// Real HTTPS, WSS, SQLite and 50 agent processes on one host. Only old history
// is synthetic. The test owns a fresh data directory and never accepts a DB path.
import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {mkdirSync, readFileSync, statfsSync, statSync, writeFileSync} from 'node:fs';
import {Agent, request} from 'node:https';
import * as os from 'node:os';
import {join} from 'node:path';
import {monitorEventLoopDelay} from 'node:perf_hooks';
import {DatabaseSync} from 'node:sqlite';
import {setTimeout as sleep} from 'node:timers/promises';
import {setup, until} from './harness.mjs';
import {logTiming} from './fixtures/log-timing.mjs';
import {registry} from './fixtures/registry.mjs';

const workers=50, history=100_000, count=20, pollMs=25;
const registryVersions=process.env.SMELTER_BENCH_EXTENSIONS==='1'?32:0;
const round=n=>Math.round(n*100)/100;
const mb=bytes=>round(bytes/1e6);
function stats(samples) {
  assert.ok(samples.length && samples.every(n=>Number.isFinite(n) && n>=0));
  const sorted=[...samples].sort((a,b)=>a-b);
  const p=q=>round(sorted[Math.ceil(sorted.length*q)-1]);
  return {n:samples.length, p50:p(.5), p95:p(.95), p99:p(.99), max:p(1)};
}

// RSS and lifetime high-water mark per process, not private or heap bytes.
function memory(server, agents) {
  const pids=[server,...agents].map(child=>child.pid);
  let rows;
  if (process.platform==='win32') {
    const script='$ErrorActionPreference="Stop"; Get-Process -Id '+pids.join(',')+
      ' | Select-Object Id,WorkingSet64,PeakWorkingSet64 | ConvertTo-Json -Compress';
    const out=execFileSync(join(process.env.SystemRoot,'System32/WindowsPowerShell/v1.0/powershell.exe'),
      ['-NoProfile','-NonInteractive','-Command',script],{encoding:'utf8',timeout:20000,windowsHide:true});
    const byId=new Map(JSON.parse(out).map(r=>[r.Id,{rss:r.WorkingSet64,peak:r.PeakWorkingSet64}]));
    rows=pids.map(id=>byId.get(id));
  } else {
    rows=pids.map(id=>{
      const s=readFileSync('/proc/'+id+'/status','utf8');
      return {rss:Number(s.match(/^VmRSS:\s+(\d+) kB/m)[1])*1024,
              peak:Number(s.match(/^VmHWM:\s+(\d+) kB/m)[1])*1024};
    });
  }
  assert.ok(rows.every(r=>r?.rss>0 && r.peak>0));
  const [main,...pool]=rows;
  return {server:mb(main.rss), serverPeak:mb(main.peak), agent:stats(pool.map(r=>mb(r.rss))),
    maxAgentPeak:mb(Math.max(...pool.map(r=>r.peak))), sumAgents:mb(pool.reduce((n,r)=>n+r.rss,0))};
}

// Prepare a batch of direct runs on the stopped test server. Queue the whole
// batch before finalizing it so no fixture is the other's diagnostic baseline.
function seed(path) {
  const db=new DatabaseSync(path);
  try {
    assert.equal(db.prepare('SELECT count(*) n FROM runs').get().n,0);
    db.exec("BEGIN IMMEDIATE");
    db.exec("INSERT INTO agents(id,digest) VALUES ('00000000-0000-4000-8000-000000000000','synthetic')");
    db.exec("WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<"+history+") "+
      "INSERT INTO runs (run_id,job_id,attempt_id,agent_id,command,status,created_at) "+
      "SELECT printf('10000000-0000-4000-8000-%012d',i),printf('20000000-0000-4000-8000-%012d',i),"+
      "printf('30000000-0000-4000-8000-%012d',i),'00000000-0000-4000-8000-000000000000',"+
      "'[\"probe\",\"--version\"]','queued',1700000000000+i FROM seq");
    db.exec("UPDATE runs SET status='succeeded',exit_code=0; COMMIT");
    assert.equal(db.prepare("SELECT count(*) n FROM runs WHERE status='succeeded'").get().n,history);
    assert.equal(db.prepare('SELECT count(*) n FROM diagnostic_attempts').get().n,history);
  } finally { db.close(); }
}

const h=await setup();
const {bin,serverDir,serverUrl,dir}=h;
const dbFile=join(serverDir,'smelter.db');
const client=new Agent({keepAlive:true,maxSockets:workers});
const ca=readFileSync(join(serverDir,'cert.pem'));
const auth='Bearer '+readFileSync(join(serverDir,'admin.token'),'utf8').trim();
function api(url, body, timing) {
  return new Promise((resolve,reject)=>{
    if (timing) timing.start=process.hrtime.bigint();
    const req=request(serverUrl+'/api/v1/'+url,{agent:client,ca,method:body?'POST':'GET',
      headers:{authorization:auth,'Content-Type':'application/json'}},res=>{
      if (timing) {
        timing.headers=process.hrtime.bigint();
        timing.server=res.headers['x-smelter-log-us'];
        timing.mode=res.headers['x-smelter-log-mode'];
        timing.source=res.headers['x-smelter-log-source'];
      }
      let text='';
      res.setEncoding('utf8');
      res.on('data',chunk=>text+=chunk);
      res.on('error',reject);
      res.on('end',()=>{
        if (res.statusCode!==200) return reject(Error(url+' HTTP '+res.statusCode));
        try { resolve(JSON.parse(text)); } catch (e) { reject(e); }
      });
    });
    // On Windows req.finish may be delivered after res.end on loopback.
    if (timing) req.once('socket',()=>{timing.socket=process.hrtime.bigint()});
    req.on('error',reject);
    req.setTimeout(30000,()=>req.destroy(Error('test request timed out')));
    req.end(body?JSON.stringify(body):undefined);
  });
}

// The harness readiness probe uses the CLI's full history, larger here than
// execFileSync's output cap. Probe /access on the same temporary origin.
let server;
async function launch() {
  server=spawn(bin('smelter'),['--data-dir',serverDir,'serve','--listen',new URL(serverUrl).host],
    {cwd:dir,stdio:'inherit',windowsHide:true});
  await once(server,'spawn');
  await until(async()=>{
    assert.equal(server.exitCode,null,'server exited');
    try { return (await api('access')).role==='admin'; } catch { return false; }
  });
}
async function stop() {
  if (!server || server.exitCode!==null || server.signalCode!==null) return;
  const exited=once(server,'exit');
  server.kill();
  await exited;
}
async function connected() {
  const db=new DatabaseSync(dbFile,{readOnly:true});
  try {
    const q=db.prepare('SELECT count(*) n FROM agents WHERE capabilities IS NOT NULL');
    await until(()=>q.get().n===workers,60000);
    const caps=db.prepare("SELECT capabilities FROM agents WHERE capabilities IS NOT NULL").all();
    for (const {capabilities} of caps) {
      const current=JSON.parse(capabilities);
      assert.equal(current.extensions?.length ?? 0,registryVersions);
      assert.equal(current.extension_registry?.status,'ready');
    }
    return {
      capabilityBytes:caps.reduce((n,r)=>n+Buffer.byteLength(r.capabilities),0),
      registeredDbMB:mb(db.prepare('PRAGMA page_count').get().page_count * db.prepare('PRAGMA page_size').get().page_size),
    };
  } finally { db.close(); }
}

const start=(...args)=>api('runs',{command:[process.execPath,'-e',...args]});
const status=id=>api('runs/'+id);
const logs=(id,offset=0,timing)=>api('runs/'+id+'/log?offset='+offset,undefined,timing);
async function timed(fn) {
  const t=performance.now();
  await fn();
  return round(performance.now()-t);
}
const producer=[
  "const fs=require('node:fs'), gate=process.argv[1];",
  "const abort=setTimeout(()=>process.exit(2),90000);",
  "console.log('ready');",
  "const wait=setInterval(()=>{",
  " if(!fs.existsSync(gate)) return;",
  " clearInterval(wait); clearTimeout(abort); let i=0;",
  " const timer=setInterval(()=>{",
  "   console.log(i,process.hrtime.bigint().toString());",
  "   if (++i===Number(process.argv[2])) clearInterval(timer);",
  " },100);",
  "},25);",
].join('\n');

async function stream(id,offset) {
  const samples=[], polls=[];
  let due;
  let tail='';
  const end=Date.now()+30000;
  while (samples.length<count) {
    assert.ok(Date.now()<end,'incomplete stream '+id);
    const poll={due};
    const chunk=await logs(id,offset,poll);
    const received=process.hrtime.bigint();
    poll.end=received;
    polls.push(poll);
    offset=chunk.next;
    const lines=(tail+chunk.text).split('\n');
    tail=lines.pop();
    for (const line of lines) {
      const [seq,stamp]=line.trim().split(' ');
      assert.equal(Number(seq),samples.length);
      samples.push({stamp:BigInt(stamp),pollIndex:polls.length-1});
    }
    if (tail) poll.partial=true;
    if (samples.length<count) {
      due=process.hrtime.bigint()+BigInt(pollMs)*1000000n;
      await sleep(pollMs);
    }
  }
  assert.equal(samples.length,count);
  await until(async()=>(await status(id)).status==='succeeded');
  const final=await logs(id);
  assert.equal(final.next,offset);
  assert.equal(final.text.trimEnd().split('\n').length,count+1);
  return {samples,polls};
}

async function hold() {
  const {run_id:id}=await start("console.log(process.pid); setTimeout(()=>{},60000)");
  const pid=await until(async()=>Number((await logs(id)).text.trim()));
  assert.equal((await status(id)).status,'running');
  return {id,pid};
}
async function gone(pid) {
  await until(()=>{
    try { process.kill(pid,0); return false; }
    catch (e) { if(e.code==='ESRCH') return true; throw e; }
  });
}

try {
  assert.ok(['win32','linux'].includes(process.platform),'Windows or Linux required');
  const disk=statfsSync(dir);
  // Linux can reclaim file cache from the preceding compiler run.
  const memoryKB=process.platform==='linux' &&
    readFileSync('/proc/meminfo','utf8').match(/^MemAvailable:\s+(\d+) kB/m)?.[1];
  const available=memoryKB?Number(memoryKB)*1024:os.freemem();
  assert.ok(disk.bavail*disk.bsize>1e9 && available>3e9,'reserve 1 GB disk and 3 GB available RAM');
  const report={os:os.version(),kernel:os.release(),arch:os.arch(),cpu:os.cpus()[0].model.trim(),
    logical:os.availableParallelism(),ramMB:mb(os.totalmem()),node:process.version,
    smelter:execFileSync(bin('smelter'),['--version'],{encoding:'utf8',windowsHide:true}).trim(),
    workers,history,pollMs,registryVersions};
  await h.stop(await h.startServer());
  seed(dbFile);
  report.dbMB=mb(statSync(dbFile).size);
  report.bootMs=await timed(launch);
  const agents=[];
  if (registryVersions) {
    const bytes=registry('step',registryVersions);
    for (let i=0;i<workers;i++) {
      const data=join(dir,'agent-load-'+i);
      mkdirSync(data);
      writeFileSync(join(data,'extensions.json'),bytes);
    }
  }
  report.connectMs=await timed(async()=>{
    for (let i=0;i<workers;i++) agents.push(h.startAgent('load-'+i));
    Object.assign(report,await connected());
  });
  await sleep(2500);
  report.idleMB=memory(server,agents);
  const oldest='10000000-0000-4000-8000-000000000001';
  const recent='10000000-0000-4000-8000-000000100000';
  const lookup=[],page=[];
  for(let i=0;i<30;i++) {
    lookup.push(await timed(async()=>assert.equal((await status(oldest)).run_id,oldest)));
    page.push(await timed(async()=>{
      const rows=await api('runs?limit=200&include_active=true');
      assert.equal(rows.length,200);
      assert.equal(rows[0].run_id,recent);
    }));
  }
  report.oldestMs=stats(lookup);
  report.pageMs=stats(page);
  const top=await api('runs?limit=2');
  assert.deepEqual(top.map(r=>r.run_id),[recent,'10000000-0000-4000-8000-000000099999']);
  const next=await api('runs?limit=2&before='+top[1].run_id);
  assert.deepEqual(next.map(r=>r.run_id),['10000000-0000-4000-8000-000000099998',
    '10000000-0000-4000-8000-000000099997']);
  const gate=join(dir,'gate');
  const jobs=[];
  report.toBusyMs=await timed(async()=>{
    const tasks=await Promise.all(agents.map(()=>start(producer,gate,String(count))));
    const ids=new Set();
    await Promise.all(tasks.map(async({run_id:id})=>{
      const chunk=await until(async()=>{
        const part=await logs(id);
        return part.text.trim()==='ready' && part;
      },60000);
      const run=await status(id);
      assert.equal(run.status,'running');
      ids.add(run.agent_id);
      jobs.push({id,offset:chunk.next});
    }));
    assert.equal(ids.size,workers);
    assert.ok(!ids.has(null));
  });
  report.busyMB=memory(server,agents);
  const active=await api('runs?limit=2&include_active=true');
  assert.equal(active.length,workers);
  assert.deepEqual(new Set(active.map(r=>r.run_id)),new Set(jobs.map(j=>j.id)));
  let streams;
  const loop=monitorEventLoopDelay({resolution:10});
  loop.enable();
  report.finishMs=await timed(async()=>{
    const pending=jobs.map(({id,offset})=>stream(id,offset));
    writeFileSync(gate,'release');
    streams=await Promise.all(pending);
  });
  loop.disable();
  const samples=streams.flatMap(({samples,polls})=>
    samples.map(({stamp,pollIndex})=>Number(polls[pollIndex].end-stamp)/1e6));
  report.logsMs=stats(samples);
  report.over250=samples.filter(t=>t>250).length;
  // Calculate the breakdown after concurrent HTTP polling has finished.
  report.trace=logTiming(streams,stats,round);
  report.trace.eventLoopMs={n:loop.count,resolution:10,p50:round(loop.percentile(50)/1e6),
    p95:round(loop.percentile(95)/1e6),p99:round(loop.percentile(99)/1e6),max:round(loop.max/1e6)};
  report.afterLogsMB=memory(server,agents);
  report.fullListMs=await timed(async()=>{
    const rows=await api('runs');
    assert.equal(rows.length,history+workers);
    assert.equal(rows.at(-1).run_id,oldest);
  });
  await sleep(1000);
  report.afterListMB=memory(server,agents);

  const first=await hold();
  report.cancelMs=await timed(async()=>{
    await api('runs/'+first.id+'/cancel',{});
    await until(async()=>(await status(first.id)).status==='cancelled');
    await gone(first.pid);
  });
  const interrupted=await hold();
  report.reconnectMs=await timed(async()=>{
    await stop();
    await gone(interrupted.pid);
    await launch();
    assert.equal((await status(interrupted.id)).status,'lost');
    assert.equal((await status(first.id)).status,'cancelled');
    assert.equal((await logs(interrupted.id)).text.trim(),String(interrupted.pid));
    await connected();
  });
  const last=await start("console.log('recovered')");
  await until(async()=>(await status(last.run_id)).status==='succeeded');
  assert.equal((await logs(last.run_id)).text.trim(),'recovered');
  console.log('M6_LOAD '+JSON.stringify(report));
} finally {
  client.destroy();
  try { await stop(); } finally { await h.cleanup(); }
}
