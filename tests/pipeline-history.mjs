// smelt-d68.1. A real release CLI and HTTPS server, synthetic *past*
// pipelines. Work only in a fresh, stopped test installation for seeding.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {randomUUID} from 'node:crypto';
import {readFileSync,writeFileSync} from 'node:fs';
import {Agent,request} from 'node:https';
import {join} from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {setup} from './harness.mjs';

const baseline=process.env.SMELTER_HISTORY_V1; // optional trusted 1.0.1 executable
const call=(exe,args)=>execFileSync(exe,args,{encoding:'utf8',windowsHide:true,
  timeout:30000,maxBuffer:40*1024*1024,stdio:'pipe'});
if (baseline) assert.equal(call(baseline,['--version']).trim(),'smelter 1.0.1');

function memory(pid) {
  let rss,peak;
  if (process.platform==='win32') {
    const cmd='Get-Process -Id '+pid+' | Select-Object WorkingSet64,PeakWorkingSet64 | ConvertTo-Json';
    const result=JSON.parse(call(join(process.env.SystemRoot,'System32/WindowsPowerShell/v1.0/powershell.exe'),
      ['-NoProfile','-NonInteractive','-Command',cmd]));
    rss=result.WorkingSet64;
    peak=result.PeakWorkingSet64;
  } else {
    const status=readFileSync('/proc/'+pid+'/status','utf8');
    rss=Number(status.match(/^VmRSS:\s+(\d+) kB/m)[1])*1024;
    peak=Number(status.match(/^VmHWM:\s+(\d+) kB/m)[1])*1024;
  }
  return {rssMB:+(rss/1e6).toFixed(2),peakMB:+(peak/1e6).toFixed(2)};
}

function seed(file,plan,count) {
  const db=new DatabaseSync(file);
  const ids=[];
  try {
    assert.equal(db.prepare('PRAGMA user_version').get().user_version,9);
    assert.equal(db.prepare('SELECT count(*) n FROM pipelines').get().n,0);
    // Without an old binary reproduce its schema by removing only this additive index.
    if (!baseline) db.exec('DROP INDEX run_history');
    assert.equal(db.prepare("SELECT count(*) n FROM sqlite_master WHERE name='run_history'").get().n,0);
    db.exec('BEGIN');
    const insert=db.prepare('INSERT INTO pipelines(pipeline_id,plan,created_at) VALUES (?,?,?)');
    const attempt=db.prepare('INSERT INTO runs(run_id,job_id,attempt_id,command,created_at,status,exit_code,pipeline_id,name,current) VALUES (?,?,?,?,?,?,?,?,?,?)');
    const json=JSON.stringify(plan);
    for(let i=0;i<count;i++) {
      const id=randomUUID(), time=1700000000000+Math.floor(i/10);
      ids.push(id);
      insert.run(id,json,time);
      for(const [name,job] of Object.entries(plan.jobs)) {
        const jobId=randomUUID(), cmd=JSON.stringify(job.command);
        // Keep a superseded attempt under the first job in the oldest pipeline.
        if (i===0 && name==='build')
          attempt.run(randomUUID(),jobId,randomUUID(),cmd,time,'lost',null,id,name,0);
        attempt.run(randomUUID(),jobId,randomUUID(),cmd,time,'succeeded',0,id,name,1);
      }
    }
    db.exec('COMMIT');
  } finally { db.close(); }
  return ids.reverse();
}

async function measure(count,steps) {
  // Use the harness's normal process cleanup for both generations.
  const programs={smelter:baseline};
  const h=await setup(({dir})=>({serverDir:join(dir,'server'),programs,
    agents:{trusted:{data:join(dir,'agent')}}}));
  const {dir,bin,serverDir,serverUrl}=h;
  const agent=new Agent({keepAlive:true});
  try {
    const args=['--data-dir',serverDir,'--server',serverUrl,'--json'];
    const dbPath=join(serverDir,'smelter.db');
    const file=join(dir,'sample.yml');
    writeFileSync(file,steps===2 ? readFileSync(join(import.meta.dirname,'../examples/smelter.yml')) :
      'version: 1\njobs:\n  build:\n    command: [node, --version]\n    safe_retry: true\n');
    const plan=h.cli('pipeline',file,'--dry-run');
    const boot=await h.startServer();
    assert.deepEqual(h.cli('pipelines'),[]);
    await h.stop(boot);
    const ids=seed(dbPath,plan,count);
    delete programs.smelter;
    const cli=bin('smelter');
    const server=await h.startServer();
    const db=new DatabaseSync(dbPath,{readOnly:true});
    try {
      assert.equal(db.prepare('PRAGMA user_version').get().user_version,9);
      const query=db.prepare('EXPLAIN QUERY PLAN SELECT * FROM runs WHERE pipeline_id=? ORDER BY rowid');
      assert.match(query.all(ids[0]).map(r=>r.detail).join(' '),/SEARCH runs USING INDEX run_history/);
    } finally { db.close(); }
    const pageBefore=memory(server.pid);
    const pageStart=performance.now();
    const chunk=call(cli,[...args,'pipelines','--limit','50']);
    const pageMs=Math.round(performance.now()-pageStart);
    const pageAfter=memory(server.pid);
    const page=JSON.parse(chunk);
    assert.deepEqual(page.map(p=>p.pipeline_id),ids.slice(0,50));
    const last=h.cli('pipelines','--limit','1','--before',ids.at(-2));
    assert.equal(last.length,1);
    assert.equal(last[0].pipeline_id,ids.at(-1));
    assert.equal(last[0].runs.length,steps+1);
    assert.equal(last[0].runs.at(-1).status,'lost');
    assert.ok(pageMs<15000);
    console.log('HISTORY_PAGE '+JSON.stringify({os:process.platform,count,steps,limit:50,pageMs,
      bytes:Buffer.byteLength(chunk),before:pageBefore,after:pageAfter}));
    const before=memory(server.pid);
    const start=performance.now();
    const body=call(cli,[...args,'pipelines','--all']);
    const cliMs=Math.round(performance.now()-start);
    assert.ok(cliMs<15000,`pipelines CLI took ${cliMs} ms`);
    const after=memory(server.pid);
    const result=JSON.parse(body);
    assert.equal(result.length,ids.length);
    const names=Object.keys(plan.jobs);
    for(const [i,p] of result.entries()) {
      assert.equal(p.pipeline_id,ids[i]);
      assert.equal(p.status,'succeeded');
      assert.equal(p.plan.config_hash,plan.config_hash);
      const current=p.runs.slice(0,steps);
      assert.deepEqual(current.map(r=>r.name),names);
      assert.ok(current.every(r=>r.pipeline_id===ids[i] && r.status==='succeeded'));
      assert.equal(p.runs.length,steps+Number(i===count-1));
    }
    const oldest=result.at(-1);
    assert.equal(oldest.runs.at(-1).status,'lost');
    assert.equal(oldest.runs[0].job_id,oldest.runs.at(-1).job_id);
    assert.deepEqual(h.cli('details',oldest.pipeline_id),oldest);
    if (baseline) {
      const oldClient=JSON.parse(call(baseline,[...args,'pipelines']));
      assert.equal(oldClient.length,result.length);
      for (const [i,p] of oldClient.entries()) assert.deepEqual(p,result[i]);
    }

    // Keep an export backpressured while writing independent jobs over HTTPS.
    const options={ca:readFileSync(join(serverDir,'cert.pem')),agent,
      headers:{authorization:'Bearer '+readFileSync(join(serverDir,'admin.token'),'utf8').trim(),
        'Content-Type':'application/json'}};
    const open=(path,body)=>new Promise((resolve,reject)=>{
      const req=request(serverUrl+'/api/v1/'+path,{...options,method:body?'POST':'GET',
        signal:AbortSignal.timeout(15000)},resolve);
      req.on('error',reject);
      req.end(body);
    });
    const slow=await open('pipelines');
    const times=[];
    try {
      assert.equal(slow.statusCode,200);
      for(let i=0;i<10;i++) {
        const t=performance.now();
        const response=await open('runs',JSON.stringify({command:['node','--version']}));
        assert.equal(response.statusCode,200);
        let text='';
        for await(const part of response) text+=part;
        assert.equal(JSON.parse(text).status,'queued');
        times.push(performance.now()-t);
      }
      assert.equal(slow.complete,false);
    } finally { slow.destroy(); }
    times.sort((a,b)=>a-b);
    console.log('PIPELINE_HISTORY '+JSON.stringify({os:process.platform,baseline:Boolean(baseline),
      count,steps,cliMs,bytes:Buffer.byteLength(body),before,after,
      enqueueMs:{n:times.length,p50:+times[4].toFixed(2),max:+times.at(-1).toFixed(2)}}));
  } finally { agent.destroy(); await h.cleanup(); }
}
await measure(6500,2);
await measure(12001,1);
