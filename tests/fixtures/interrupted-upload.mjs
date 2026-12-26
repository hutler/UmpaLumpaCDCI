// Drive the artifact transport with the real worker's temporary lease while its
// command waits. This lets us stop between bytes, or between upload and Finished.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {existsSync, readFileSync, readdirSync, statSync, writeFileSync} from 'node:fs';
import {request} from 'node:https';
import {join} from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {until} from '../harness.mjs';

export async function interruptedUploads({h, post, change, save}, worker, qa) {
  const {cli, dir, serverDir, serverUrl} = h;
  const blobs = join(serverDir, 'artifacts');
  const ca = readFileSync(join(serverDir, 'cert.pem'));
  const {token} = JSON.parse(readFileSync(join(dir, 'agent-m5', 'agent.json')));
  const lost = [];
  for (const mode of ['partial','complete','cancel']) {
    const bytes = Buffer.alloc(512 * 1024, mode==='partial' ? 1 : mode==='complete' ? 2 : 3);
    const sha256 = createHash('sha256').update(bytes).digest('hex');
    const gate = join(dir, 'resume-' + mode);
    save('tide.yml', {version:1, jobs:{pack:{
      safe_retry:true, artifacts:mode==='cancel'?['partial.bin','Tide.zip']:['Tide.zip'],
      command:[process.execPath, '-e',
        'const fs=require("fs"); if(fs.existsSync(process.argv[1])) fs.copyFileSync(process.argv[1],"Tide.zip"); else setTimeout(()=>{},120000)', gate],
    }}});
    const {pipeline_id, runs:[{run_id}]} = cli('start','tide');
    const attempt = await until(() => cli('status',run_id).attempt_id);
    const before = new Set(readdirSync(blobs));
    const upload = (hash=sha256,path='Tide.zip') => {
      let req;
      const result = new Promise((resolve,reject) => {
        req = request(serverUrl+'/api/v1/attempts/'+attempt+'/artifact?path='+path, {
          method:'PUT', ca, agent:false, headers:{
            authorization:'Bearer '+token, 'x-smelter-sha256':hash, 'content-length':bytes.length,
          },
        }, res => { res.resume(); resolve(res.statusCode); });
        req.on('error',reject);
        req.setTimeout(15000, () => req.destroy(new Error('upload timed out')));
      });
      return {req,result};
    };
    if (mode==='cancel') {
      const protectedBytes=Buffer.alloc(bytes.length,7);
      const first=upload(createHash('sha256').update(protectedBytes).digest('hex'),'partial.bin');
      first.req.end(protectedBytes);
      assert.equal(await first.result,201);
    }
    const {req,result} = upload();
    if (mode==='partial') {
      const aborted = assert.rejects(result, {code:'ECONNRESET'});
      req.write(bytes.subarray(0, bytes.length/2));
      const stage = await until(() => readdirSync(blobs).find(file =>
        !before.has(file) && statSync(join(blobs,file)).size > 0));
      req.destroy();
      await aborted;
      await until(() => !existsSync(join(blobs,stage)));
      assert.ok(!existsSync(join(blobs,sha256)));
    } else if (mode==='complete') {
      // Same content, competing requests. Losing the path race must not
      // delete the winner's file. A different digest must leave no blob.
      const competing = upload();
      req.end(bytes);
      competing.req.end(bytes);
      assert.deepEqual((await Promise.all([result, competing.result])).sort(),[201,409]);
      const other = Buffer.alloc(bytes.length,9);
      const conflict = createHash('sha256').update(other).digest('hex');
      const duplicate = upload(conflict);
      duplicate.req.end(other);
      assert.equal(await duplicate.result,409);
      assert.ok(!existsSync(join(blobs,conflict)));
      assert.deepEqual(readFileSync(join(blobs,sha256)),bytes);
    }
    assert.deepEqual(cli('artifacts',run_id),[]);
    // Start *before* losing the lease. A PUT begun after loss only tests auth.
    const late = mode==='partial' ? upload() : {req,result};
    if (mode!=='complete') {
      late.req.write(bytes.subarray(0,bytes.length/2));
      await until(() => readdirSync(blobs).some(file =>
        file.startsWith('.smelter-upload-') && !before.has(file) && statSync(join(blobs,file)).size > 0));
    }
    if (mode==='cancel') cli('cancel',run_id);
    else await h.stop(worker);
    await until(() => cli('status',run_id).status===(mode==='cancel'?'cancelled':'lost'));
    if (mode!=='complete') {
      late.req.end(bytes.subarray(bytes.length/2));
      assert.equal(await late.result,409);
      assert.ok(!existsSync(join(blobs,sha256)));
      if (mode==='cancel') continue;
    }
    const stale = upload();
    stale.req.end(bytes);
    assert.equal(await stale.result,403);
    lost.push({run_id,sha256});
    await post('publisher',change(qa.id,{action:'assign',run_id,sha256}),422);
    assert.equal(cli('channels','tide').find(r=>r.active && r.channel==='qa').id,qa.id);
    writeFileSync(gate,bytes);
    worker = h.startAgent('m5');
    const retry = await until(() => cli('details',pipeline_id).runs.find(r=>r.status==='succeeded'));
    assert.notEqual(retry.attempt_id,attempt);
    const [item] = cli('artifacts',retry.run_id);
    assert.equal(item.size,bytes.length);
    assert.equal(item.sha256,sha256);
  }
  return {worker, check:async () => {
    for (const {run_id,sha256} of lost) {
      assert.equal(cli('status',run_id).status,'lost');
      assert.deepEqual(cli('artifacts',run_id),[]);
      const out = join(dir,run_id+'.zip');
      assert.throws(()=>cli('download',run_id,'Tide.zip','--out',out),/404/);
      assert.ok(!existsSync(out));
      await post('publisher',change(qa.id,{action:'assign',run_id,sha256}),422);
    }
  }};
}

// Model an abrupt server exit during receive, and between persistence and
// SQLite commit. Keep a second pending upload of the existing manual QA blob.
export function auditStorage({cli,dir,serverDir},qaHash) {
  const folder=join(serverDir,'artifacts');
  const stage='.smelter-upload-000000000000000';
  const put=text=>{
    const hash=createHash('sha256').update(text).digest('hex');
    writeFileSync(join(folder,hash),text);
    return hash;
  };
  const crash=put('interrupted');
  const old=put('unmanaged');
  writeFileSync(join(folder,stage+'1'),'partial');
  const db=new DatabaseSync(join(serverDir,'smelter.db'));
  try {
    const add=db.prepare('INSERT INTO artifact_uploads(stage,sha256) VALUES (?,?)');
    add.run(stage+'1',null);
    add.run(stage+'2',crash);
    add.run(stage+'3',qaHash);
  } finally { db.close(); }
  const backup=join(dir,'journal-copy');
  cli('backup','--out',backup);
  for (const name of [stage+'1',crash]) {
    assert.ok(existsSync(join(folder,name)));
    assert.ok(!existsSync(join(backup,'data','artifacts',name)));
  }
  assert.ok(existsSync(join(backup,'data','artifacts',qaHash)));
  assert.ok(existsSync(join(backup,'data','artifacts',old)));
  return () => {
    for (const name of [stage+'1',crash]) assert.ok(!existsSync(join(folder,name)));
    const preview=()=>cli('artifact-storage');
    const apply=plan=>cli('artifact-storage','--apply','--expect-plan',plan.plan_id);
    const one=preview();
    assert.equal(one.unavailable_references,2);
    assert.equal(one.unavailable_only_files,1);
    assert.equal(one.unavailable_only_bytes,512*1024);
    assert.deepEqual(one.candidates,{[old]:9});
    const another=put('after preview');
    assert.throws(()=>apply(one),/plan changed/);
    assert.ok(existsSync(join(folder,old)));
    const two=preview();
    assert.deepEqual(two.candidates,{[old]:9,[another]:13});
    assert.equal(apply(two).removed_files,2);
    assert.equal(apply(preview()).removed_files,0);
    assert.ok(existsSync(join(folder,qaHash)));
  };
}
