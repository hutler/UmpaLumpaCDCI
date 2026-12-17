// Opt-in live status test. Only use with a dedicated token on an owned PR.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash, createHmac, randomBytes } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { request } from 'node:https';
import { join } from 'node:path';
import { setup, until } from './harness.mjs';

const { GITHUB_EVENT_PATH, GITHUB_REPOSITORY: repository, SMELTER_TEST_IMAGE: image,
  SMELTER_TEST_STATUS_TOKEN: token } = process.env;
delete process.env.SMELTER_TEST_STATUS_TOKEN;
assert.ok(image && token && repository && GITHUB_EVENT_PATH);
const raw = readFileSync(GITHUB_EVENT_PATH);
const {pull_request: pr} = JSON.parse(raw);
assert.equal(pr.head.repo.full_name, repository);
assert.equal(pr.base.repo.full_name, repository);
const h = await setup();
const api = 'https://api.github.com';
const url = 'https://github.com/' + repository + '.git';
const secret = randomBytes(32).toString('hex');
const check = 'smelter/snapshot';
const head = pr.head.sha;
const statusUrl = api + '/repos/' + repository + '/commits/' + head + '/statuses';
const status = async (id, state) => {
  const response = await fetch(statusUrl, {headers:{Authorization:'Bearer '+token}});
  assert.equal(response.status,200);
  return (await response.json()).find(s => s.context===check && s.state===state &&
    s.description==='Smelter '+id+' '+state);
};
const deliver = () => new Promise((resolve,reject) => {
  const req = request(h.serverUrl + '/api/v1/hooks/pr', {
    method:'POST',ca:readFileSync(join(h.serverDir,'cert.pem')),
    headers:{'X-Github-Delivery':process.env.GITHUB_RUN_ID || 'pr',
      'X-Hub-Signature-256':'sha256='+createHmac('sha256',secret).update(raw).digest('hex')},
  }, r => {r.resume(); resolve(r.statusCode);});
  req.on('error',reject).end(raw);
});
function save(name, value) {
  writeFileSync(join(h.serverDir,name),typeof value==='string'?value:JSON.stringify(value),{mode:0o600});
}
try {
  save('status.token',token);
  save('hook.secret',secret);
  save('publishers.json',[{id:'checks',provider:'github',api,token_file:'status.token'}]);
  save('events.json',{triggers:[{id:'pr',kind:'github_pr',repository,source:'code',
    branch:pr.base.ref,file:'project.yml',publisher:'checks',check,secret_file:'hook.secret'}]});
  save('project.yml',{version:1,sources:[{kind:'git',url,path:'code',branch:pr.base.ref}],
    jobs:{review:{command:['/bin/sh','-ec',
      'test -f code/Cargo.toml; test ! -e code/.git; test ! -e /sys/class/net/eth0; ' +
      'test -z "$SMELTER_TEST_STATUS_TOKEN$GITHUB_TOKEN"; sha256sum code/Cargo.lock']}}});
  await h.startServer();
  const rawRun = h.cli('run','--','whoami');
  assert.equal(await deliver(),202);
  assert.equal(await deliver(),202);
  const p = await until(()=>h.cli('pipelines')[0],60000);
  const pin = p.plan.sources[0];
  assert.ok(p.plan.isolated);
  assert.equal(pin.pr.head,head);
  assert.equal(pin.pr.base,pr.base.sha);
  assert.equal(pin.pr.number,pr.number);
  assert.equal(pin.revision,head);
  const git = (...args) => execFileSync('git',args,{encoding:'utf8'}).trim();
  assert.equal(pin.pr.tree,git('rev-parse',head+'^{tree}'));
  const pending = await until(()=>status(p.pipeline_id,'pending'));
  h.startAgent('review',['--isolation-image', image]);
  const run = await until(()=>{
    const r=h.cli('status',p.runs[0].run_id);
    return !['running','queued'].includes(r.status) && r;
  },90000);
  const log = h.cli('logs',run.run_id).text;
  assert.equal(run.status,'succeeded',JSON.stringify(run)+log);
  const expected = createHash('sha256').update(execFileSync('git',['show',head+':Cargo.lock'])).digest('hex');
  assert.ok(log.includes(expected));
  const success = await until(()=>status(p.pipeline_id,'success'));
  assert.equal(success.creator.id,pending.creator.id);
  assert.equal(h.cli('pipelines').length,1);
  assert.equal(h.cli('status',rawRun.run_id).status,'queued');
  h.cli('cancel',rawRun.run_id);
  console.log('Verified GitHub status target',pin.pr,'pipeline',p.pipeline_id,log);
} finally { await h.cleanup(); }
