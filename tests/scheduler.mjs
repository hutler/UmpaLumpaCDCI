// Exercise timeouts, loss of a running worker and replay against real binaries.
import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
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
  const worker = startAgent();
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
  const second = startAgent('second');
  const recovered = await waitFor(resilient, 'succeeded');
  assert.equal(recovered.runs.length, 3);
  const attempts = recovered.runs.filter(r => r.job_id === first.job_id);
  assert.equal(attempts.length, 2);
  assert.ok(attempts.some(r => r.status === 'lost' && r.attempt_id === first.attempt_id));
  assert.ok(attempts.some(r => r.status === 'succeeded' && r.attempt_id !== first.attempt_id));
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
} finally {
  await cleanup();
}
