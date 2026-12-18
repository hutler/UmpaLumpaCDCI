import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { logTiming } from './log-timing.mjs';

// The first line is emitted during a request. Another request misses both
// lines, then a single response delivers them with one matching flush.
function checkLogTiming() {
  const ns = ms => BigInt(ms) * 1_000_000n;
  const poll = (start, socket, headers, end, extra) => ({
    start: ns(start), socket: ns(socket), headers: ns(headers), end: ns(end), ...extra,
  });
  const polls = [
    poll(1, 3, 7, 9),
    poll(34, 35, 36, 37, {due: ns(34)}),
    poll(65, 67, 81, 90, {due: ns(62), server: '2000,3000,12000,1000'}),
  ];
  const samples = [5, 30].map(ms => ({stamp: ns(ms), pollIndex: 2}));
  const trace = logTiming([{samples, polls}], values => values, Math.round);
  const {lines} = trace;
  assert.deepEqual(lines.totalMs, [85, 60]);
  assert.deepEqual(lines.pollGapMs, [53, 32]);
  assert.deepEqual(lines.socketMs, [3, 3]);
  assert.deepEqual(lines.headersMs, [17, 15]);
  assert.deepEqual(lines.bodyMs, [12, 10]);
  assert.deepEqual(trace.polls.timerLateMs, [0, 3]);
  assert.deepEqual(trace.worst.map(line => line.priorMisses), [1, 1]);
  assert.deepEqual(lines.ageMs, [12]);
  assert.deepEqual(lines.beforeAppendLowerMs, [27]);
  assert.deepEqual(lines.beforeAppendUpperMs, [38]);
}
checkLogTiming();

const cwd = mkdtempSync(join(tmpdir(), 'smelter fixtures '));
try {
  for (const [mode, expectedCode, marker] of [
    ['build', 0, /Smelter CMake probe passed/],
    ['fail', 17, /Expected error/],
    ['tree', 0, /PARENT_PID=\d+\s+CHILD_PID=\d+/],
  ]) {
    const result = spawnSync(process.execPath, [join(import.meta.dirname, 'probe.mjs'), mode, '300'],
      { cwd, encoding: 'utf8', timeout: 90000 });
    if (result.error) throw result.error;
    const log = result.stdout + result.stderr;
    assert.equal(result.status, expectedCode, log);
    assert.match(log, marker);
    console.log(`${mode} passed (exit ${expectedCode})`);
  }
} finally {
  rmSync(cwd, { recursive: true, force: true, maxRetries: 5 });
}
