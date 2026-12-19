import assert from 'node:assert/strict';
import {spawnSync,spawn} from 'node:child_process';
import {once} from 'node:events';
import {writeFileSync} from 'node:fs';
import {randomUUID} from 'node:crypto';
import {join} from 'node:path';
import {setup,until} from './harness.mjs';

const h=await setup();
const {cli,serverDir,serverUrl,bin}=h;
const args=['--server',serverUrl,'--data-dir',serverDir,'--role','reader','--json','wait'];
function wait(id,exit,status,...options) {
  const r=spawnSync(bin('smelter'),[...args,id,...options],{windowsHide:true,encoding:'utf8',timeout:20000});
  assert.equal(r.status,exit,r.stderr+r.stdout);
  const data=JSON.parse(r.stdout);
  assert.equal(data.status,status);
  assert.equal(options.includes('--pipeline')?data.pipeline_id:data.run_id,id);
  return data;
}
try {
  const server=await h.startServer();
  const submit=code=>cli('run','--',process.execPath,'-e',code).run_id;
  const queued=submit('process.exit(17)');
  wait(queued,6,'timeout','--timeout-secs','1');
  assert.equal(cli('status',queued).status,'queued');
  cli('cancel',queued);
  wait(queued,5,'cancelled');
  assert.equal(wait(randomUUID(),8,'http_error').http_status,404);
  const agent=h.startAgent();
  const failed=submit('process.stdout.write("конец 🎮"); process.exitCode=17');
  assert.equal(wait(failed,3,'failed').exit_code,17);
  assert.equal(cli('logs',failed,'--follow').text,'конец 🎮');
  assert.equal(cli('status',failed).exit_code,17);
  wait(submit('console.log(42)'),0,'succeeded');
  const file=join(h.dir,'deps.yml');
  for(const exit of [0,17]){
    writeFileSync(file,JSON.stringify({version:1,jobs:{
      first:{command:[process.execPath,'-e','process.exit('+exit+')']},
      second:{command:[process.execPath,'--version'],needs:['first']},
    }}));
    const {pipeline_id}=cli('pipeline',file);
    const data=wait(pipeline_id,exit?3:0,exit?'failed':'succeeded','--pipeline','--timeout-secs','15');
    assert.equal(data.runs.find(r=>r.name==='first').exit_code,exit);
    assert.equal(data.runs.find(r=>r.name==='second').status,exit?'cancelled':'succeeded');
  }
  const lost=submit('console.log("active");setTimeout(()=>{},60000)');
  await until(()=>cli('logs',lost).text.includes('active'));
  await h.stop(agent);
  wait(lost,4,'lost');
  const hanging=submit('process.exit(0)');
  const child=spawn(bin('smelter'),[...args,hanging,'--timeout-secs','15'],{windowsHide:true,stdio:['ignore','pipe','pipe']});
  let text='';
  child.stdout.on('data',buf=>text+=buf);
  const closed=once(child,'close');
  await new Promise(resolve=>setTimeout(resolve,450));
  await h.stop(server);
  assert.equal((await closed)[0],7);
  assert.equal(JSON.parse(text).status,'connection_error');
  console.log('CI wait: success, exit 17, final UTF-8 bytes, dependent jobs, cancel, timeout, lost, HTTP and transport errors passed');
} finally { await h.cleanup(); }
