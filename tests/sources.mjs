// Exercise the source helper against a real read-only Lode session even on
// machines without a Docker daemon. tests/m2.mjs tests actual job execution.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { setup } from './harness.mjs';
import { setupLode } from './lode.mjs';

const h = await setup();
let depot;
try {
  depot = await setupLode(join(h.dir, 'depot'), p => writeFileSync(join(p, 'remove'), 'bye'));
  const { cli, writer, url, env } = depot;
  Object.assign(process.env, env);
  const cmd = (...args) => cli(writer, ...args);
  const { rev } = depot.advance();
  cmd('branch', 'set-type', 'main', 'mainline');
  depot.useShelfWriter();
  cmd('rm', 'remove');
  writeFileSync(join(writer, 'added'), 'hello');
  cmd('add', 'added');
  writeFileSync(join(writer, 'marker.txt'), 'changed');
  const { shelf } = cmd('shelve', '-m', 'test');
  const source = { kind: 'lode', url, branch: 'main', stream: 'mainline', path: 'assets',
    revision: String(rev), shelf: { id: shelf, version: 1 } };
  const meta = h.cli('lode-inspect', '--workspace', writer, '--url', url, '--shelf', String(shelf));
  assert.equal(meta.history.revisions[0].rev, rev);
  assert.equal(meta.streams[0].stream, 'mainline');
  assert.equal(meta.shelf.diff.length, 3);
  assert.deepEqual(meta.locks, []);
  assert.equal(meta.changelists[0].name, 'default');

  // Keep the worker's own cwd short enough to start on Windows, but push both
  // Lode caches past MAX_PATH once Smelter appends the 64-character source key.
  let agentDir = h.agentDir;
  if (process.platform === 'win32') {
    while (agentDir.length < 190) agentDir = join(agentDir, 'длинный путь');
  }

  function run(name, spec, isolated = true, failure) {
    const cwd = join(agentDir, 'work', name);
    mkdirSync(cwd, { recursive: true });
    const result = spawnSync(h.bin('smelter-agent'), ['__smelter-sync'], {
      cwd, input: JSON.stringify([[spec], isolated]), encoding: 'utf8', windowsHide: true, timeout: 30000,
    });
    if (result.error) throw result.error;
    if (failure) {
      assert.notEqual(result.status, 0);
      assert.match(result.stderr, failure);
    } else assert.equal(result.status, 0, result.stderr);
    return cwd;
  }
  const cwd = run('valid', source);
  assert.equal(readFileSync(join(cwd, 'assets', 'added'), 'utf8'), 'hello');
  assert.equal(readFileSync(join(cwd, 'assets', 'marker.txt'), 'utf8'), 'changed');
  assert(!readdirSync(join(cwd, 'assets')).includes('remove'));
  assert.deepEqual(readdirSync(cwd), ['assets']);
  assert.deepEqual(readdirSync(agentDir), ['work']);
  run('partial', { ...source, include: ['*.txt'] }, true, /partially/);
  run('stream', { ...source, stream: 'release' }, true, /stream type/);
  run('base', { ...source, revision: String(rev - 1) }, true, /base revision/);
  run('trust', source, false, /isolated checkout/);
  writeFileSync(join(writer, 'marker.txt'), 'mutated');
  cmd('shelve', '--update', String(shelf), '-m', 'latest');
  run('stale', source, true, /no longer available/);
  const view = { ...source, shelf: null, include: ['*.txt'] };
  for (const id of ['one', 'two']) {
    const cwd = run(id, view, false);
    assert.deepEqual(readdirSync(join(cwd, 'assets')), ['marker.txt']);
  }
  if (process.platform === 'win32') {
    const trusted = join(agentDir, 'cache', 'trusted');
    const caches = readdirSync(trusted, { withFileTypes: true }).filter(entry => entry.isDirectory());
    assert.equal(caches.length, 1);
    const workspace = join(trusted, caches[0].name);
    assert.ok(workspace.length >= 260);
    const inspected = h.cli('lode-inspect', '--workspace', workspace, '--url', url);
    assert.deepEqual(inspected.view.include, ['*.txt']);
  }
  console.log('Verified Lode inspection, reader-only checkout, stream, view, shelf version and base.');
} finally {
  try { await depot?.cleanup(); } finally { await h.cleanup(); }
}
