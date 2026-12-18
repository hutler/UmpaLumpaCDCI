// Regression for smelt-rsi. Hold SQLite's write lock in a throwaway database.
// One pending POST then occupies the server writer. A real agent must still
// be able to append its output, and a reader must see it before release.
import assert from 'node:assert/strict';
import {readFileSync, writeFileSync} from 'node:fs';
import {Agent, request} from 'node:https';
import {join} from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {setTimeout as sleep} from 'node:timers/promises';
import {setup, until} from './harness.mjs';

const h = await setup();
const {dir, serverDir, serverUrl} = h;
const client = new Agent({keepAlive:true});
const ca = readFileSync(join(serverDir,'cert.pem'));
const token = role => readFileSync(join(serverDir,role+'.token'),'utf8').trim();
const admin = token('admin'), reader = token('reader');

function api(path, command) {
  return new Promise((resolve,reject) => {
    const req = request(serverUrl+'/api/v1/'+path,{
      agent:client, ca, method:command?'POST':'GET', signal:AbortSignal.timeout(10000),
      headers:{authorization:'Bearer '+(command?admin:reader),'Content-Type':'application/json'},
    },res=>{
      let text='';
      res.setEncoding('utf8');
      res.on('data',chunk=>text+=chunk);
      res.on('error',reject);
      res.on('end',()=>{
        if(res.statusCode!==200) return reject(Error(path+' HTTP '+res.statusCode));
        try { resolve(JSON.parse(text)); } catch(e) { reject(e); }
      });
    });
    req.on('error',reject);
    req.end(command ? JSON.stringify({command}) : undefined);
  });
}

let db, guard;
let held = false;
function release() {
  clearTimeout(guard);
  if(held) db.exec('ROLLBACK');
  held=false;
}

try {
  await h.startServer();
  h.startAgent('writer-test');
  const gate = join(dir,'emit'), done = join(dir,'done');
  const producer = [
    "const fs=require('node:fs'); console.log('ready'); let sent=false;",
    "const timer=setInterval(()=>{",
    " if (!sent && fs.existsSync(process.argv[1])) { sent=true; console.log('new line',process.hrtime.bigint().toString()); }",
    " if (fs.existsSync(process.argv[2])) clearInterval(timer);",
    "},20);",
  ].join('\n');
  const {run_id:id} = await api('runs',[process.execPath,'-e',producer,gate,done]);
  const run='runs/'+id, log=run+'/log';
  const initial=await until(async()=>{
    const chunk=await api(log);
    return chunk.text.trim()==='ready' && chunk;
  });
  const file=join(serverDir,'logs',id+'.log');
  await Promise.all([api(run),api(log),api('access')]); // warm independent TLS connections
  db=new DatabaseSync(join(serverDir,'smelter.db'));
  db.exec('BEGIN IMMEDIATE');
  held=true;
  // Fail on ordering rather than an absolute latency threshold. The watchdog
  // lets a regressed request drain before SQLite's busy timeout expires.
  guard=setTimeout(release,3000);
  const blocked=async response=>({value:await response,early:held});
  const controls=async()=>{
    await sleep(100); // allow the POST on the warm connection to reach SQLite
    return blocked(api(run));
  };
  const probe=async()=>{
    try {
      await sleep(150);
      assert.equal((await api('access')).role,'reader');
      writeFileSync(gate,'ok');
      // Start timing the HTTP request only after WSS delivery and disk visibility.
      let marker;
      while(held && !(marker=readFileSync(file,'utf8').match(/new line (\d+)\r?\n$/))) await sleep(5);
      assert.ok(marker,'new line did not reach the server log while writer was held');
      const observed=Number(process.hrtime.bigint()-BigInt(marker[1]))/1e6;
      const visible=performance.now();
      const chunk=await api(log+'?offset='+initial.next);
      const response=performance.now();
      console.log('Log contention',JSON.stringify({diskObservedByMs:Math.round(observed),
        getMs:Math.round(response-visible),readWhileLocked:held}));
      assert.equal(chunk.text,marker[0]);
      assert.equal(chunk.next,initial.next+Buffer.byteLength(chunk.text));
      assert.equal(chunk.eof,true);
      return held;
    } finally { release(); }
  };
  const [submitted,status,independent]=await Promise.all([
    blocked(api('runs',[process.execPath,'--version'])), controls(), probe(),
  ]);
  assert.ok(submitted.value.run_id);
  assert.equal(submitted.early,false,'writer was not blocked');
  assert.equal(status.value.status,'running');
  assert.equal(status.early,false,'status did not queue behind writer');
  assert.equal(independent,true,'log reader queued behind writer');
  writeFileSync(done,'ok');
  await until(async()=>(await api(run)).status==='succeeded');
  assert.equal((await api(log)).text,readFileSync(file,'utf8'));

  // An old cursor falls back to the file. The 256 KiB response boundary
  // splits a UTF-8 character just before the buffered end of this run.
  const prefix=256*1024-1;
  const large=await api('runs',[process.execPath,'-e',
    "process.stdout.write('a'.repeat(262143)+'βz')"]);
  const largeRun='runs/'+large.run_id;
  await until(async()=>(await api(largeRun)).status==='succeeded');
  const part=await api(largeRun+'/log');
  assert.equal(part.next,prefix);
  assert.equal(part.eof,false);
  assert.equal(part.text,'a'.repeat(prefix));
  const from=offset=>api(largeRun+'/log?offset='+offset);
  assert.deepEqual(await from(part.next),{text:'βz',next:prefix+3,eof:true});
  await assert.rejects(from(prefix+1),/HTTP 400/);
  assert.deepEqual(await from(prefix+2),{text:'z',next:prefix+3,eof:true});
  assert.deepEqual(await from(prefix+3),{text:'',next:prefix+3,eof:true});
  await assert.rejects(from(prefix+4),/HTTP 400/);
  await assert.rejects(api('runs/00000000-0000-4000-8000-000000000000/log'),/HTTP 404/);
} finally {
  release();
  db?.close();
  client.destroy();
  await h.cleanup();
}
