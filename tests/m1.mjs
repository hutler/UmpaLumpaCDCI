// End-to-end frozen sources, real parallel work and cross-agent artifacts.
// Run once with Git, then with --vcs lode and a real lode + loded on PATH.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { setup, until } from './harness.mjs';
import { cmake } from './fixtures/probe.mjs';
import { setupLode } from './lode.mjs';

function prepare(dir) {
  copyFileSync(join(import.meta.dirname, 'fixtures', 'pipeline.mjs'), join(dir, 'pipeline.mjs'));
  writeFileSync(join(dir, 'CMakeLists.txt'), [
    'cmake_minimum_required(VERSION 3.16)',
    'project(marker C)',
    'file(READ marker.txt REVISION)',
    'configure_file(main.c.in main.c @ONLY)',
    'add_executable(probe "${CMAKE_CURRENT_BINARY_DIR}/main.c")',
  ].join('\n') + '\n');
  writeFileSync(join(dir, 'main.c.in'), '#include <stdio.h>\nint main(void) { puts("@REVISION@"); return 0; }\n');
}

function setupGit(dir) {
  mkdirSync(dir);
  const git = (...args) => execFileSync('git', ['-c', 'user.name=Smelter test',
    '-c', 'user.email=test@example.invalid', '-c', 'commit.gpgsign=false', ...args],
    { cwd: dir, windowsHide: true, encoding: 'utf8' }).trim();
  git('init', '-b', 'main');
  prepare(dir);
  function commit(value) {
    writeFileSync(join(dir, 'marker.txt'), value);
    git('add', '.');
    git('commit', '-m', value);
    return git('rev-parse', 'HEAD');
  }
  return { url: dir, initial: commit('one'), advance: () => commit('two') };
}

const h = await setup();
const { dir, cli, vcs } = h;
const gate = join(dir, 'go');
const file = join(dir, 'smelter.yml');
const details = pipeline => cli('details', pipeline.pipeline_id);
const job = (pipeline, name) => pipeline.runs.find(r => r.name === name);
const log = run => cli('logs', run.run_id).text;

function checkProgress(pipeline) {
  for (const run of pipeline.runs) {
    if (['failed', 'lost', 'cancelled'].includes(run.status)) {
      throw Error([run.name, run.status, run.reason, log(run)].join(' '));
    }
  }
  return pipeline;
}

async function waiting(pipeline, name) {
  await until(() => {
    const run = job(checkProgress(details(pipeline)), name);
    return run.status === 'running' && log(run).includes('Pinned marker: one');
  }, 90000);
}

async function verify(pipeline) {
  const result = await until(() => {
    const current = checkProgress(details(pipeline));
    return current.status === 'succeeded' && current;
  }, 180000);
  assert.deepEqual(result.plan, pipeline.plan);
  assert.equal(result.runs.length, 3);
  const built = job(result, 'compile');
  const tested = job(result, 'verify');
  assert.ok(built.agent_id && tested.agent_id && built.agent_id !== tested.agent_id);
  assert.equal(built.capabilities.tools.sdk, '1.0');
  assert.equal(tested.agent_id, job(result, 'inspect').agent_id);
  const [artifact] = cli('artifacts', built.run_id);
  assert.equal(artifact.attempt_id, built.attempt_id);
  assert.equal(artifact.job_id, built.job_id);
  assert.ok(artifact.size > 0);
  assert.match(artifact.sha256, /^[a-f0-9]{64}$/);
  for (const run of [built, tested]) {
    const output = log(run);
    assert.ok(output.includes('Pinned marker: one'));
    assert.ok(output.includes('SHA256=' + artifact.sha256));
  }
  console.log(vcs, 'two agents compiled and ran the same executable:', artifact.sha256);
  return result;
}

let source;
try {
  assert.ok(['git', 'lode'].includes(vcs));
  const repo = join(dir, 'repo');
  source = vcs === 'git' ? setupGit(repo) : await setupLode(repo, prepare);
  Object.assign(process.env, source.env);
  const tool = cmake();
  const command = role => [process.execPath, 'src/pipeline.mjs', role, gate, '${mode}', tool];
  const config = {
    version: 1,
    parameters: { mode: 'Debug' },
    sources: [{ kind: vcs, url: source.url, branch: 'main', path: 'src' }],
    jobs: {
      compile: { command: command('compile'), requires: { labels: ['builder'], tools: {sdk: '1.0'} },
        artifacts: ['out/program.bin'] },
      inspect: { command: command('inspect'), requires: { labels: ['tester'] } },
      verify: { command: command('verify'), requires: { labels: ['tester'] },
        needs: ['compile', 'inspect'], inputs: [{from: 'compile', path: 'out/program.bin'}] },
    },
  };
  writeFileSync(file, JSON.stringify(config));
  const server = await h.startServer();
  h.startAgent('builder', ['--tool', 'sdk=1.0']);
  const pipeline = cli('pipeline', file, '--param', 'mode=Release');
  const revision = pipeline.plan.sources[0].revision;
  if (vcs === 'git') assert.equal(revision, source.initial);
  await waiting(pipeline, 'compile');
  const latest = source.advance();
  const moved = cli('pipeline', file, '--dry-run').sources[0].revision;
  assert.equal(moved, String(latest.rev ?? latest));
  assert.notEqual(moved, revision);
  // A brand new agent starts with no cached copy of the original revision.
  h.startAgent('tester');
  await waiting(pipeline, 'inspect');
  const current = details(pipeline);
  assert.equal(job(current, 'compile').status, 'running');
  assert.equal(job(current, 'verify').status, 'queued');
  assert.equal(job(current, 'verify').attempt_id, null);
  console.log(vcs, 'branch moved', revision, '->', moved, 'while two independent jobs held the original input');
  writeFileSync(gate, 'release');
  const finished = await verify(pipeline);
  writeFileSync(file, 'invalid: edited after execution');
  await h.stop(server);
  await h.startServer();
  assert.deepEqual(details(pipeline), finished);
  const repeat = cli('retry', pipeline.pipeline_id);
  assert.notEqual(repeat.pipeline_id, pipeline.pipeline_id);
  assert.deepEqual(repeat.plan, pipeline.plan);
  await verify(repeat);
  assert.equal(cli('pipelines').length, 2);
  console.log(vcs, 'replayed the saved snapshot after restart, dirty workspaces and a YAML change');
} finally {
  try { await source?.cleanup?.(); } finally { await h.cleanup(); }
}
