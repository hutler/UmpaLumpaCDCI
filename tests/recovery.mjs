// Exercise the real TLS listener and binaries. No test-only server endpoints.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { request } from 'node:https';
import { join } from 'node:path';
import { performance } from 'node:perf_hooks';
import { setup, until } from './harness.mjs';

const { serverDir, serverUrl, cli, startServer, startAgent, stop, cleanup } = await setup();
const ca = readFileSync(join(serverDir, 'cert.pem'));

// Keep credentials out of assertion failures and debug output.
function post(path, body) {
  return new Promise((resolve, reject) => {
    const req = request(new URL('/api/v1/' + path, serverUrl), {
      ca, method: 'POST', agent: false, headers: { 'Content-Type': 'application/json' },
    }, res => {
      res.resume();
      res.on('end', () => resolve(res.statusCode));
      res.on('error', reject);
    });
    req.setTimeout(5000, () => req.destroy(new Error('POST timed out')));
    req.on('error', reject);
    req.end(JSON.stringify(body));
  });
}

function alive(pid) {
  try { process.kill(pid, 0); return true; }
  catch (e) { if (e.code === 'ESRCH') return false; throw e; }
}

try {
  const first = await startServer();
  assert.ok([401, 403].includes(await post('runs', { command: [process.execPath, '-v'] })));
  const token = cli('token');
  assert.ok(token.token);
  const replies = await Promise.all([post('register', token), post('register', token)]);
  assert.equal(replies.filter(code => code >= 200 && code < 300).length, 1);
  assert.equal(replies.filter(code => [401, 403, 409].includes(code)).length, 1);
  console.log('Anonymous execution refused, exactly one concurrent registration succeeded');

  const discarded = cli('run', '--', process.execPath, '-v').run_id;
  assert.equal(cli('cancel', discarded).status, 'cancelled');
  const task = cli('run', '--', process.execPath, '-e',
    'console.log("PID=" + process.pid); setTimeout(() => {}, 90000)').run_id;
  assert.equal(cli('status', task).status, 'queued');
  const start = performance.now();
  const agent = startAgent();
  await until(() => cli('status', task).status === 'running');
  console.log('Agent startup to running (ms):', Math.round(performance.now() - start));
  const pid = await until(() => Number(cli('logs', task).text.match(/PID=(\d+)/)?.[1]));
  assert.ok(alive(pid));
  const next = cli('run', '--', process.execPath, '-e',
    'process.stdout.write("Привет 🌍".repeat(20000))').run_id;
  assert.equal(cli('status', next).status, 'queued');
  await stop(first);
  await until(() => !alive(pid));
  await startServer();
  assert.equal(cli('status', task).status, 'lost');
  assert.ok(cli('logs', task).text.includes('PID=' + pid));
  assert.equal(cli('status', discarded).status, 'cancelled');
  await until(() => cli('status', next).status === 'succeeded');
  assert.equal(agent.exitCode, null, 'the original agent should reconnect');
  assert.ok(cli('logs', next).text === 'Привет 🌍'.repeat(20000), 'UTF-8 log truncated or corrupted');
  assert.equal(cli('list').length, 3);
  console.log('Server interruption stopped the process, preserved logs and queue, and agent reconnected');
} finally {
  await cleanup();
}
