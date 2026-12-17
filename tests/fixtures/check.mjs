import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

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
