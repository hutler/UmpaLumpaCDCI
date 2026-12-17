// This script runs from the pinned source tree on each agent.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';

const [role, gate, mode, cmake] = process.argv.slice(2);
assert.equal(mode, 'Release');
assert.equal(process.env.LODE_TOKEN_FILE, undefined);
assert.equal(process.env.SMELTER_DATA_DIR, undefined);
assert.equal(readFileSync('src/marker.txt', 'utf8'), 'one');
assert.ok(!existsSync('src/stray') && !existsSync('stray'));
console.log('Pinned marker: one');
const binary = 'out/program.bin';
if (role === 'compile' || role === 'inspect') {
  // The driver opens the gate after advancing main and observing both jobs.
  const deadline = Date.now() + 90000;
  while (!existsSync(gate)) {
    assert.ok(Date.now() < deadline, 'timed out waiting for the branch update');
    await sleep(100);
  }
  if (role === 'compile') {
    execFileSync(cmake, ['-S', 'src', '-B', 'build'], { stdio: 'inherit' });
    execFileSync(cmake, ['--build', 'build', '--config', mode], { stdio: 'inherit' });
    mkdirSync('out');
    copyFileSync(process.platform === 'win32' ? 'build/Release/probe.exe' : 'build/probe', binary);
  }
} else {
  assert.equal(role, 'verify');
  const executable = process.platform === 'win32' ? 'run.exe' : 'run';
  copyFileSync(binary, executable);
  chmodSync(executable, 0o700);
  assert.equal(execFileSync(resolve(executable), {encoding:'utf8'}).trim(), 'one');
}
if (role !== 'inspect') {
  console.log('SHA256=' + createHash('sha256').update(readFileSync(binary)).digest('hex'));
}
// A future attempt on this agent must not see either file or the change.
writeFileSync('src/marker.txt', 'dirty');
writeFileSync('src/stray', 'untracked');
writeFileSync('stray', 'untracked');
