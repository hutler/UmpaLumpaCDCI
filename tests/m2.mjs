// End-to-end Git + Lode, server-side engine selection, real event cursor and Checks.
// With SMELTER_TEST_IMAGE set, execute the review inside a Linux Docker container.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHmac, randomBytes } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { request } from 'node:https';
import { join } from 'node:path';
import { setup, until } from './harness.mjs';
import { setupLode } from './lode.mjs';
import { cmake } from './fixtures/probe.mjs';

const h = await setup();
const { dir, serverDir, cli } = h;
const image = process.env.SMELTER_TEST_IMAGE;
const secret = randomBytes(32).toString('hex');
const save = (name, value) => {
  const file = join(serverDir, name);
  writeFileSync(file, JSON.stringify(value), { mode: 0o600 });
  return file;
};
const terminal = async p => until(() => {
  const result = cli('details', p.pipeline_id);
  return ['failed','lost','cancelled','succeeded'].includes(result.status) && result;
}, 90000);
async function success(p) {
  const result = await terminal(p);
  assert.equal(result.status, 'succeeded', JSON.stringify(result.runs) + cli('logs', result.runs[0].run_id).text);
  return result;
}
function send(event, id, valid = true) {
  const body = JSON.stringify(event, null, 2) + '\n';
  const mac = createHmac('sha256', secret).update(valid ? body : body.trim()).digest('hex');
  return new Promise((resolve, reject) => {
    const req = request(h.serverUrl + '/api/v1/hooks/shelf', {
      method: 'POST', ca: readFileSync(join(serverDir, 'cert.pem')),
      headers: {'X-Lode-Delivery': id, 'X-Lode-Signature': 'sha256=' + mac, 'Content-Type':'application/json'},
    }, res => { res.resume(); resolve(res.statusCode); });
    req.on('error', reject).end(body);
  });
}

let depot;
try {
  const repo = join(dir, 'code');
  mkdirSync(repo);
  const git = (...args) => execFileSync('git', ['-c', 'user.name=Smelter test',
    '-c', 'user.email=test@example.invalid', '-c', 'commit.gpgsign=false', ...args],
    { cwd: repo, windowsHide: true, encoding: 'utf8' }).trim();
  git('init', '-b', 'main');
  function commit(value) {
    writeFileSync(join(repo,'version'), value);
    writeFileSync(join(repo,'main.c.in'), '#include <stdio.h>\nint main(void) {puts("@CODE@-@DATA@"); return 0;}\n');
    writeFileSync(join(repo,'CMakeLists.txt'), [
      'cmake_minimum_required(VERSION 3.16)',
      'project(engine C)',
      'file(READ version CODE)',
      'file(READ ../assets/marker.txt DATA)',
      'configure_file(main.c.in main.c @ONLY)',
      'add_executable(engine "${CMAKE_CURRENT_BINARY_DIR}/main.c")',
      'if(CMAKE_SYSTEM_NAME STREQUAL "Linux")',
      '  target_link_options(engine PRIVATE -static)',
      'endif()',
    ].join('\n') + '\n');
    writeFileSync(join(repo,'build.cjs'), `const {execFileSync: run} = require('node:child_process');
      const tool = process.argv[2];
      run(tool, ['-S','game','-B','out'], {stdio:'inherit'});
      run(tool, ['--build','out','--config','Release'], {stdio:'inherit'});
      const exe = process.platform==='win32' ? 'out/Release/engine.exe' : 'out/engine';
      console.log('Engine output=' + run(exe,{encoding:'utf8'}).trim());
      require('node:fs').copyFileSync(exe,'engine.bin');`);
    git('add', '.');
    git('commit','-m',value);
    return git('rev-parse','HEAD');
  }
  const firstSha = commit('one');
  depot = await setupLode(join(dir,'depot'));
  Object.assign(process.env, depot.env);
  const { writer, env, identity } = depot;
  const token_file = identity('ci-publisher','read','checks');
  let server = await h.startServer();
  h.startAgent('trusted');
  const sources = [
    {kind:'git', url:repo, path:'game'},
    {kind:'lode', url:depot.url, path:'assets'},
  ];
  const buildFile = save('engine.yml', {version:1, sources, jobs:{
    build:{ command:[process.execPath,'game/build.cjs',cmake()], artifacts:['engine.bin'] }
  }});
  const first = await success(cli('pipeline',buildFile));
  assert.equal(first.plan.sources[0].revision, firstSha);
  const artifact = p => cli('artifacts',p.runs[0].run_id)[0].sha256;
  const output = p => cli('logs',p.runs[0].run_id).text.match(/Engine output=([a-z-]+)/)?.[1];
  assert.equal(output(first),'one-one');
  const sha = commit('two');
  const rev = depot.advance().rev;
  const replay = await success(cli('retry',first.pipeline_id));
  assert.deepEqual(replay.plan,first.plan);
  assert.equal(output(replay),output(first));
  const second = await success(cli('pipeline',buildFile));
  assert.equal(second.plan.config_hash,first.plan.config_hash);
  assert.equal(output(second),'two-two');
  assert.notEqual(artifact(first),artifact(second));
  console.log('Replayed both revisions after moving both branches. Engine SHA-256',artifact(second));
  await h.stop(server);
  const engine = {pipeline:first.plan.config_hash,job:'build',path:'engine.bin'};
  const api = env.LODE_SERVER, read_token_file = env.LODE_TOKEN_FILE;
  save('publishers.json', [{id:'report',provider:'lode',api,token_file,read_token_file}]);
  writeFileSync(join(serverDir,'hook.secret'),secret,{mode:0o600});
  const check = 'smelter/review';
  save('events.json',{triggers:[{id:'shelf',kind:'lode_shelf',repository:'game',source:'assets',
    branch:'main',api,file:'review.yml',publisher:'report',check,read_token_file,
    secret_file:'hook.secret',poll_secs:1}]});
  const review = {version:1,sources,engine,jobs:{inspect:{command:['/bin/sh','-ec',
    'chmod +x engine.bin; echo "Engine $(./engine.bin) shelf $(cat assets/marker.txt)"; test "$(cat game/version)" = two; ' +
    'test "$(cat assets/marker.txt)" = reviewed; test ! -e game/.git; test ! -e .smelter-sync; ' +
    'test ! -e /var/run/docker.sock; test ! -e /sys/class/net/eth0; test "$(id -u)" != 0; ' +
    'test -z "$LODE_TOKEN_FILE$SMELTER_SECRET_CANARY$GITHUB_TOKEN"; echo verified']}}};
  save('review.yml',review);
  depot.useShelfWriter();
  const marker = join(writer,'marker.txt');
  writeFileSync(marker,'draft');
  const {shelf} = depot.cli(writer,'shelve','-m','draft');
  function update(value) {
    writeFileSync(marker,value);
    return depot.cli(writer,'shelve','--update',String(shelf),'-m',value).version;
  }
  assert.equal(update('reviewed'),2);
  const event = depot.cli(writer,'events','--after','0').events.at(-1);
  assert.equal(event.data.version,2);
  const checks = v => depot.cli(writer,'checks',shelf+'@'+v).checks.filter(c => c.name===check);
  const state = (v, s) => until(() => checks(v).find(c => c.state===s),45000);
  const reviews = () => cli('pipelines').filter(p=>p.plan.sources[1]?.shelf);
  server = await h.startServer(); // no webhook for v2. Read after the outage.
  await state(2,'pending');
  assert.equal(await send(event,'a',false),401);
  assert.equal(await send(event,'a'),202);
  assert.equal(await send(event,'a'),202);
  assert.equal(await send(event,'b'),202);
  const [p] = reviews();
  assert.ok(p.plan.isolated);
  assert.equal(p.plan.sources[1].revision,String(rev));
  assert.equal(p.plan.sources[0].revision,sha);
  assert.deepEqual(p.plan.sources[1].shelf,{id:shelf,version:2});
  assert.deepEqual(p.plan.engine,{...engine,run_id:second.runs[0].run_id,sha256:artifact(second)});
  assert.equal(p.status,'queued');
  assert(!JSON.stringify(p).includes(secret));
  await h.stop(server);
  server = await h.startServer();
  assert.equal(await send(event,'c'),202);
  assert.equal(reviews().length,1);
  // A later successful build cannot change the engine of a queued review.
  const newer = await success(cli('retry',first.pipeline_id));
  assert.equal(output(newer),'one-one');
  assert.deepEqual(cli('details',p.pipeline_id).plan,p.plan);
  if (image) {
    process.env.SMELTER_SECRET_CANARY = secret;
    h.startAgent('isolated',['--isolation-image', image]);
    const checked = await success(p);
    assert.match(cli('logs',checked.runs[0].run_id).text,/Engine two-two shelf reviewed/);
    const report = await state(2,'success');
    assert.ok(report.summary.includes(p.pipeline_id));
    console.log('Isolated shelf', shelf+'@2', 'passed with pinned engine', p.plan.engine.sha256);
  } else {
    cli('cancel',p.runs[0].run_id);
    await state(2,'cancelled');
    console.log('No container configured. Verified review stayed queued on trusted worker.');
  }
  await h.stop(server);
  assert.equal(update('changed'),3);
  assert.deepEqual(checks(3),[]);
  await h.startServer();
  await until(() => reviews().length===2,30000);
  const [latest] = reviews();
  assert.equal(latest.plan.sources[1].shelf.version,3);
  assert.equal(latest.plan.engine.sha256,artifact(newer));
  if (image) {
    const changed = await terminal(latest);
    assert.equal(changed.status,'failed');
    assert.match(cli('logs',changed.runs[0].run_id).text,/Engine one-one shelf changed/);
    await state(3,'failure');
    assert.equal(checks(2)[0].state,'success');
    const old = cli('retry',p.pipeline_id);
    assert.deepEqual(old.plan,p.plan);
    const failed = await terminal(old);
    assert.equal(failed.status,'failed');
    assert.match(JSON.stringify(failed.runs) + cli('logs',old.runs[0].run_id).text,/shelf|source sync/i);
  } else {
    await state(3,'pending');
    cli('cancel',latest.runs[0].run_id);
    await state(3,'cancelled');
  }
  console.log('Real Lode Checks, missed updates, raw signatures, deduplication and version separation passed.');
} finally {
  try { await depot?.cleanup(); } finally { await h.cleanup(); }
}
