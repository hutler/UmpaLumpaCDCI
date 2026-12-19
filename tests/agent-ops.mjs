// Real HTTPS, two local workers, temporary installer key, no external publisher.
import assert from 'node:assert/strict';
import {execFileSync,spawn} from 'node:child_process';
import {once} from 'node:events';
import {copyFileSync,mkdirSync,readFileSync,renameSync,writeFileSync} from 'node:fs';
import {join,resolve} from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';
import {setup,until} from './harness.mjs';
import {installed} from './fixtures/installed.mjs';

assert.ok(!process.env.SMELTER_TEST_PUBLIC_KEY,'Only disposable installs are allowed');
let install,file;
const h=await setup(options=>{
  file=options.file;
  install=installed(options);
  return install;
});
const {cli,dir,agentDir,serverDir,serverUrl}=h;
const a=install.agents.trusted;
const agentPath=join(agentDir,'agent.json');
const read=path=>readFileSync(path,'utf8');
const run=(exe,...args)=>execFileSync(exe,args,{encoding:'utf8',timeout:60000,windowsHide:true}).trim();
const control=(cmd,...args)=>run(join(a.root,file('smelter-setup')),cmd,a.root,...args);
const runState=(id,state)=>until(()=>cli('status',id).status===state);
const queue=()=>cli('queue');
const plan=job=>{
  const yaml=join(dir,'agent-test.yml');
  writeFileSync(yaml,JSON.stringify({version:1,jobs:{job:{...job,requires:{labels:['trusted']}}}}));
  return cli('pipeline',yaml);
};
const gate=join(dir,'finish');
const wait=[process.execPath,'-e','console.log("active");const timer=setInterval(()=>{if(require("fs").existsSync(process.argv[1])) clearInterval(timer)},100)',gate];
const command=[process.execPath,'-v'];
let unauthorized;

try {
  let server=await h.startServer();
  let primary=h.startAgent('trusted');
  const other=h.startAgent('other');
  await until(()=>queue().agents.length===2);
  const credentials=read(agentPath);
  const {agent_id:id,token}=JSON.parse(credentials);
  const inspect=(...args)=>cli('agent',id,...args);
  const current=plan({command:wait}).runs[0].run_id;
  await until(()=>cli('logs',current).text.includes('active'));
  for(const role of ['reader','operator','publisher']){
    for(const action of ['drain','resume']) {
      assert.throws(()=>cli('--role',role,'agent',id,action),/401|403/);
    }
  }
  assert.equal(inspect().draining,false);
  const draining=inspect('drain');
  assert.equal(draining.attempt_id,cli('status',current).attempt_id);
  assert.equal(draining.run_id,current);
  assert.ok(draining.online && draining.draining && !draining.ready_to_stop);
  assert.deepEqual(inspect('drain'),draining);
  const next=plan({command}).runs[0].run_id;
  const parallel=cli('run','--',...command).run_id;
  await runState(parallel,'succeeded');
  assert.notEqual(cli('status',parallel).agent_id,id);
  const slot=queue().agents.find(a=>a.id===id);
  assert.equal(slot.attempt_id,draining.attempt_id);
  assert.ok(slot.draining && slot.busy && !slot.ready_to_stop);
  writeFileSync(gate,'ok');
  await runState(current,'succeeded');
  assert.equal(inspect().ready_to_stop,true);
  assert.equal(cli('status',next).status,'queued');
  assert.ok(queue().waiting.find(r=>r.run_id===next).reasons.includes('maintenance'));

  // Update just the paused worker while the server and other worker stay live.
  await h.stop(primary);
  await until(()=>!inspect().online);
  const candidate=join(dir,'candidate');
  mkdirSync(candidate);
  for(const name of ['smelter','smelter-agent','smelter-setup','smelter-game']){
    copyFileSync(join(dir,'package',file(name)),join(candidate,file(name)));
  }
  run(process.execPath,resolve(import.meta.dirname,'../scripts/sign-release.mjs'),
    'sign',join(dir,'temporary.key'),candidate);
  control('update','--package',candidate);
  const updated=control('path');
  assert.notEqual(updated,a.path);
  a.path=updated;
  install.programs['smelter-agent']=updated;
  primary=h.startAgent('trusted');
  await until(()=>inspect().ready_to_stop);
  assert.equal(cli('status',next).status,'queued');
  assert.equal(inspect('resume').draining,false);
  await runState(next,'succeeded');
  assert.equal(cli('status',next).agent_id,id);
  console.log('Drain, live peer, authorized resume and signed installer update verified');

  // Losing a publishing attempt never causes an automatic retry, even after resume.
  const publishing=plan({publish:true,command:[...wait.slice(0,-1),join(dir,'never')]});
  const runId=publishing.runs[0].run_id;
  await until(()=>cli('logs',runId).text.includes('active'));
  assert.equal(inspect('drain').run_id,runId);
  await h.stop(primary);
  await runState(runId,'lost');
  const disconnected=inspect();
  assert.ok(disconnected.draining && !disconnected.online && !disconnected.ready_to_stop);
  primary=h.startAgent('trusted');
  await until(()=>inspect().ready_to_stop);
  await h.stop(server);
  await delay(2400);
  server=await h.startServer();
  await until(()=>queue().agents.length===2);
  assert.ok(inspect().ready_to_stop);
  assert.equal(primary.exitCode,null);
  assert.equal(other.exitCode,null);
  inspect('resume');
  const final=plan({command}).runs[0].run_id;
  await runState(final,'succeeded');
  assert.equal(cli('details',publishing.pipeline_id).runs.length,1);
  assert.throws(()=>cli('retry',publishing.pipeline_id),/409/);
  console.log('Disconnected publication lost without retry, persisted drain and group reconnect verified');

  inspect('drain');
  await h.stop(primary);
  await h.stop(other);
  await h.stop(server);
  const snapshot=join(dir,'backup');
  const backup=cli('backup','--out',snapshot);
  cli('rotate-tokens','--confirm');
  server=await h.startServer();
  const start=performance.now();
  unauthorized=spawn(updated,['--data-dir',agentDir,'--ca',join(serverDir,'cert.pem'),'--server',serverUrl],
    {cwd:dir,windowsHide:true,stdio:['ignore','pipe','pipe']});
  let log='';
  for(const stream of [unauthorized.stdout,unauthorized.stderr]) stream.on('data',data=>{log+=data;});
  await until(()=>unauthorized.exitCode!==null,20000);
  assert.ok(!log.includes(token),'credential in logs');
  assert.ok(unauthorized.exitCode!==0);
  assert.ok(performance.now()-start>=2900);
  assert.equal(log.match(/Reconnecting in /g)?.length,2);
  assert.match(log,/re-enroll/);
  assert.ok(read(agentPath)===credentials,'credentials modified');
  assert.ok(inspect().revoked);
  assert.throws(()=>inspect('resume'),/409/);
  // Administrators retain the old identity outside the working data directory.
  renameSync(agentPath,join(dir,'retired.json'));
  renameSync(join(dir,'trusted.token'),join(dir,'old-enrollment.token'));
  primary=h.startAgent('trusted');
  await until(()=>queue().agents.length===1);
  assert.notEqual(JSON.parse(read(agentPath)).agent_id,id);
  await runState(plan({command}).runs[0].run_id,'succeeded');
  await h.stop(primary);
  await h.stop(server);
  renameSync(serverDir,join(dir,'old-data'));
  cli('restore','--from',snapshot,'--sha256',backup.sha256);
  await h.startServer();
  assert.ok(inspect().revoked && inspect().draining);
  assert.throws(()=>inspect('resume'),/409/);
  console.log('Revocation, backoff, manual re-enrollment and restored maintenance state verified');
} finally {
  if(unauthorized?.pid && unauthorized.exitCode===null && unauthorized.signalCode===null){
    const exited=once(unauthorized,'exit');
    unauthorized.kill();
    await exited;
  }
  await h.cleanup();
}
