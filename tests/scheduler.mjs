// Exercise timeouts, loss of a running worker and replay against real binaries.
import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { createServer, connect } from 'node:net';
import { once } from 'node:events';
import { setup, until } from './harness.mjs';

const h = await setup();
const { cli, dir, startServer, startAgent, cleanup, stop } = h;
const file = join(dir, 'smelter.yml');
const start = jobs => {
  writeFileSync(file, JSON.stringify({ version: 1, jobs }));
  return cli('pipeline', file).pipeline_id;
};
const details = id => cli('details', id);
const waitFor = async (id, status) => until(() => {
  const snapshot = details(id);
  return snapshot.status === status && snapshot;
});
const sleep = [process.execPath, '-e', 'console.log("started"); setTimeout(() => {}, 60000)'];
const command = [process.execPath, '-v'];
const waitUntilStarted = async id => {
  const { runs: [run] } = await waitFor(id, 'running');
  await until(() => cli('logs', run.run_id).text.includes('started'));
  return run;
};

try {
  await startServer();
  const idle = startAgent();
  const agentId = await until(() => cli('queue').agents[0]?.id);
  await stop(idle);
  await until(() => !cli('queue').agents.length);
  const pending = start({ queued: { command } });
  const [unassigned] = details(pending).runs;
  assert.equal(unassigned.status, 'queued');
  assert.equal(unassigned.attempt_id, null);
  assert.deepEqual(cli('queue').waiting[0].reasons, ['no_agents']);
  const worker = startAgent();
  const resumed = await waitFor(pending, 'succeeded');
  assert.equal(resumed.runs.length, 1);
  assert.equal(resumed.runs[0].agent_id, agentId);
  assert.equal(resumed.runs[0].run_id, unassigned.run_id);
  assert.ok(resumed.runs[0].attempt_id);
  const capacity = start({ large: { command, requires: { disk_mb: 999999999 } } });
  const [large] = details(capacity).runs;
  const hint = await until(() => cli('queue').waiting.find(r => r.run_id === large.run_id)?.disk);
  assert.equal(hint.agent_id, agentId);
  assert.equal(hint.required_mb, 999999999);
  assert.ok(hint.measured_at_ms > 0 && hint.available_mb > 0);
  cli('cancel', large.run_id);
  await waitFor(start({ small: { command, requires: { disk_mb: 1 } } }), 'succeeded');
  const timed = start({
    hang: { command: sleep, timeout_secs: 1, safe_retry: true },
    downstream: { command, needs: ['hang'] },
  });
  const result = await waitFor(timed, 'failed');
  assert.equal(result.runs.length, 2);
  assert.match(result.runs.find(r => r.name === 'hang').reason, /time.?out|timed out/);
  const skipped = result.runs.find(r => r.name === 'downstream');
  assert.equal(skipped.status, 'cancelled');
  assert.equal(skipped.attempt_id, null);
  console.log('Timeout is terminal and blocked descendants never start');

  const gate = join(dir, 'ready');
  const resilient = start({
    compile: {
      command: [process.execPath, '-e',
        'if (!require("node:fs").existsSync(process.argv[1])) { console.log("started"); setTimeout(() => {}, 60000) }',
        gate],
      safe_retry: true,
    },
    verify: { command, needs: ['compile'] },
  });
  const first = await waitUntilStarted(resilient);
  await stop(worker);
  await until(() => cli('status', first.run_id).status === 'lost');
  writeFileSync(gate, 'ready');
  const second = startAgent();
  const recovered = await waitFor(resilient, 'succeeded');
  assert.equal(recovered.runs.length, 3);
  const attempts = recovered.runs.filter(r => r.job_id === first.job_id);
  assert.equal(attempts.length, 2);
  assert.ok(attempts.some(r => r.status === 'lost' && r.attempt_id === first.attempt_id));
  assert.ok(attempts.some(r => r.status === 'succeeded' && r.attempt_id !== first.attempt_id
    && r.run_id !== first.run_id && r.agent_id === agentId));
  assert.equal(recovered.runs.find(r => r.name === 'verify').status, 'succeeded');
  console.log('Only the safe step retried, with a different attempt and its original job ID');

  // Harmless local command marked as a publication. No external service is contacted.
  const publishing = start({ publish: { command: sleep, publish: true } });
  await waitUntilStarted(publishing);
  await stop(second);
  const unknown = await waitFor(publishing, 'lost');
  assert.equal(unknown.runs.length, 1);
  assert.match(unknown.runs[0].reason, /verify/);
  assert.throws(() => cli('retry', publishing), /409/);
  const confirmed = cli('retry', publishing, '--confirm-publish');
  assert.deepEqual(confirmed.plan, unknown.plan);
  assert.equal(confirmed.status, 'queued');
  assert.equal(cli('cancel', confirmed.runs[0].run_id).status, 'cancelled');
  console.log('Interrupted publication requires explicit confirmation, no automatic retry');

  // Leave the server side TCP socket open while withholding heartbeats.
  // Only lease expiry, not a TCP close, can resolve the running attempt.
  const pairs = new Map();
  const proxy = createServer(client => {
    const upstream = connect(Number(new URL(h.serverUrl).port), '127.0.0.1');
    pairs.set(client, upstream);
    const close = () => { client.destroy(); upstream.destroy(); pairs.delete(client); };
    for (const socket of [client, upstream]) {
      socket.on('error', close);
      socket.on('close', close);
    }
    client.pipe(upstream).pipe(client);
  }).listen(0, '127.0.0.1');
  try {
    await once(proxy, 'listening');
    const endpoint = 'https://127.0.0.1:' + proxy.address().port;
    const silent = startAgent('silent', [], undefined, endpoint);
    const ordinary = start({ ordinary: { command: sleep } });
    const running = await waitUntilStarted(ordinary);
    for (const [client, upstream] of pairs) {
      client.unpipe(upstream);
      upstream.unpipe(client);
      client.removeAllListeners('close');
      client.removeAllListeners('error');
      client.on('error', () => {});
    }
    const cut = Date.now();
    await stop(silent);
    await until(() => cli('status', running.run_id).status === 'lost', 20000);
    assert.ok(Date.now() - cut > 10000, 'expected a missed heartbeat, not immediate disconnect');
    assert.equal(details(ordinary).runs.length, 1);
    startAgent('silent', [], undefined, endpoint);
    await until(() => cli('queue').agents.some(a => a.id === running.agent_id));
    assert.equal(details(ordinary).status, 'lost');
    console.log('Manual restart and silent worker lease expiry verified');
  } finally {
    proxy.close();
    for (const [client, upstream] of pairs) { client.destroy(); upstream.destroy(); }
  }
} finally {
  await cleanup();
}
