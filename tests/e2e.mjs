// Invoke the public CLI and separate HTTPS server and agent from a clean directory.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { get } from 'node:https';
import { join } from 'node:path';
import { setup, until } from './harness.mjs';

const { serverDir, serverUrl, bin, cli, startServer, startAgent, stop, cleanup } = await setup();
const fixture = join(import.meta.dirname, 'fixtures', 'probe.mjs');
const completed = [];

function alive(pid) {
  try { process.kill(pid, 0); return true; }
  catch (e) { if (e.code === 'ESRCH') return false; throw e; }
}

function page(path) {
  return new Promise((resolve, reject) => {
    const req = get(new URL(path, serverUrl), {
      ca: readFileSync(join(serverDir, 'cert.pem')), agent: false,
    }, res => {
      let body = '';
      res.setEncoding('utf8');
      res.on('data', chunk => { body += chunk; });
      res.on('error', reject);
      res.on('end', () => res.statusCode === 200 ? resolve(body) : reject(Error(path + ' not served')));
    });
    req.setTimeout(5000, () => req.destroy(new Error('Page timed out')));
    req.on('error', reject);
  });
}

async function verify(id, expected, code, pattern) {
  const run = await until(() => {
    const status = cli('status', id);
    return !['queued', 'running', 'cancelling'].includes(status.status) && status;
  }, 90000);
  const { text } = cli('logs', id);
  assert.equal(run.status, expected, run.reason ?? text);
  if (code !== undefined) assert.equal(run.exit_code, code);
  assert.match(text, pattern);
  completed.push({ run, text });
  console.log(id, run.status, 'exit', run.exit_code, pattern.source);
}

let follower;
try {
  const server = await startServer();
  const started = Date.now();
  const agent = startAgent();
  const run = (...args) => cli('run', '--', process.execPath, ...args).run_id;
  await verify(run('-e', 'console.log("hello Smelter")'), 'succeeded', 0, /hello Smelter/);
  console.log('Agent startup through first verified command (ms):', Date.now() - started);

  await verify(run(fixture, 'build'), 'succeeded', 0, /Smelter CMake probe passed/);
  await verify(run(fixture, 'fail'), 'failed', 17, /Expected error <script>/);

  const id = run(fixture, 'tree');
  follower = spawn(bin('smelter'), ['--data-dir', serverDir, '--server', serverUrl, 'logs', id, '--follow'],
    { stdio: ['ignore', 'pipe', 'inherit'], windowsHide: true });
  let stream = '';
  follower.stdout.setEncoding('utf8').on('data', part => { stream += part; });
  const result = await until(() => stream.match(/PARENT_PID=(\d+)\s+CHILD_PID=(\d+)\s/));
  const pids = result.slice(1).map(Number);
  assert.ok(pids.every(alive));
  assert.equal(cli('status', id).status, 'running');
  console.log('Live output confirmed before cancellation, PIDs', pids);
  cli('cancel', id);
  await verify(id, 'cancelled', undefined, /CHILD_PID/);
  await until(() => follower.exitCode !== null);
  assert.equal(follower.exitCode, 0);
  assert.equal(stream, completed.at(-1).text);
  await until(() => !pids.some(alive), 5000);
  console.log('Both processes gone');

  assert.match(await page('/runs/' + id), /src="\/app.js"/);
  assert.match(await page('/app.js'), /Console output/);
  assert.match(await page('/app.css'), /\.terminal/);
  console.log('Embedded UI available over HTTPS');

  await stop(agent);
  await stop(server);
  await startServer();
  const history = cli('list');
  assert.equal(history.length, completed.length);
  for (const { run, text } of completed) {
    assert.deepEqual(history.find(item => item.run_id === run.run_id), run);
    assert.deepEqual(cli('status', run.run_id), run);
    assert.equal(cli('logs', run.run_id).text, text);
  }
  console.log('History, statuses and complete logs survived server restart');
} finally {
  if (follower?.exitCode === null) follower.kill();
  await cleanup();
}
