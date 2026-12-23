// Drive the artifact transport with the real worker's temporary lease while its
// command waits. This lets us stop between bytes, or between upload and Finished.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {existsSync, readFileSync, readdirSync, statSync, writeFileSync} from 'node:fs';
import {request} from 'node:https';
import {join} from 'node:path';
import {until} from '../harness.mjs';

export async function interruptedUploads({h, post, change, save}, worker, qa) {
  const {cli, dir, serverDir, serverUrl} = h;
  const blobs = join(serverDir, 'artifacts');
  const ca = readFileSync(join(serverDir, 'cert.pem'));
  const {token} = JSON.parse(readFileSync(join(dir, 'agent-m5', 'agent.json')));
  const lost = [];
  for (const partial of [true, false]) {
    const bytes = Buffer.alloc(512 * 1024, partial ? 1 : 2);
    const sha256 = createHash('sha256').update(bytes).digest('hex');
    const gate = join(dir, 'resume-' + partial);
    save('tide.yml', {version:1, jobs:{pack:{
      safe_retry:true, artifacts:['Tide.zip'],
      command:[process.execPath, '-e',
        'const fs=require("fs"); if(fs.existsSync(process.argv[1])) fs.copyFileSync(process.argv[1],"Tide.zip"); else setTimeout(()=>{},120000)', gate],
    }}});
    const {pipeline_id, runs:[{run_id}]} = cli('start','tide');
    const attempt = await until(() => cli('status',run_id).attempt_id);
    const before = new Set(readdirSync(blobs));
    const upload = () => {
      let req;
      const result = new Promise((resolve,reject) => {
        req = request(serverUrl+'/api/v1/attempts/'+attempt+'/artifact?path=Tide.zip', {
          method:'PUT', ca, agent:false, headers:{
            authorization:'Bearer '+token, 'x-smelter-sha256':sha256, 'content-length':bytes.length,
          },
        }, res => { res.resume(); resolve(res.statusCode); });
        req.on('error',reject);
        req.setTimeout(15000, () => req.destroy(new Error('upload timed out')));
      });
      return {req,result};
    };
    const {req,result} = upload();
    if (partial) {
      const aborted = assert.rejects(result, {code:'ECONNRESET'});
      req.write(bytes.subarray(0, bytes.length/2));
      const stage = await until(() => readdirSync(blobs).find(file =>
        !before.has(file) && statSync(join(blobs,file)).size > 0));
      req.destroy();
      await aborted;
      await until(() => !existsSync(join(blobs,stage)));
      assert.ok(!existsSync(join(blobs,sha256)));
    } else {
      req.end(bytes);
      assert.equal(await result,201);
    }
    assert.deepEqual(cli('artifacts',run_id),[]);
    await h.stop(worker);
    await until(() => cli('status',run_id).status==='lost');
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
