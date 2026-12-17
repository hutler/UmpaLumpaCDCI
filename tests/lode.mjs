// Start a disposable, loopback-only Lode depot. Requires the real lode and loded binaries.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';

export async function setupLode(dir, prepare = () => {}) {
  dir = resolve(dir);
  mkdirSync(dir);
  const writer = join(dir, 'writer');
  const data = join(dir, 'data');
  const bin = process.env.LODED || 'loded';
  const config = join(data, 'loded.toml');
  const listener = createServer().listen(0, '127.0.0.1');
  await once(listener, 'listening');
  const address = '127.0.0.1:' + listener.address().port;
  listener.close();
  await once(listener, 'close');
  const server = 'http://' + address;
  const url = server + '/game';
  const env = {
    LODE_SERVER: server,
    LODE_CONFIG_DIR: join(dir, 'client'),
    LODE_TOKEN_FILE: join(dir, 'admin.token'),
    LODE_TOKEN: '',
  };
  const cleanEnv = Object.fromEntries(Object.entries(process.env)
    .filter(([name]) => !name.toUpperCase().startsWith('LODE_')));
  const options = { cwd: dir, env: cleanEnv, windowsHide: true };
  const cli = (cwd, ...args) => {
    const result = spawnSync('lode', ['--json', ...args], {
      ...options, cwd, env: { ...cleanEnv, ...env }, encoding: 'utf8', timeout: 30000,
    });
    if (result.error) throw result.error;
    if (result.status !== 0) throw Error('lode ' + args[0] + ' failed: ' + JSON.parse(result.stdout).error.code);
    return JSON.parse(result.stdout);
  };
  let daemon;
  async function cleanup() {
    if (daemon?.pid && daemon.exitCode === null && daemon.signalCode === null) {
      const stopped = once(daemon, 'exit');
      daemon.kill();
      await stopped;
    }
    rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  }
  try {
    const init = spawnSync(bin, ['init', data], { ...options, encoding: 'utf8', timeout: 30000 });
    if (init.error) throw init.error;
    if (init.status !== 0) throw Error('loded init failed');
    const token = init.stdout.trim().split(/\r?\n/).at(-1);
    writeFileSync(env.LODE_TOKEN_FILE, token, { mode: 0o600, flag: 'wx' });
    writeFileSync(config, 'listen = "' + address + '"\ndata_dir = "."\n[modules]\nchecks = true\n');
    daemon = spawn(bin, ['serve', '--config', config], { ...options, stdio: 'ignore' });
    await once(daemon, 'spawn');
    const end = Date.now() + 15000;
    while (true) {
      if (daemon.exitCode !== null) throw Error('loded exited during startup');
      try {
        cli(dir, 'whoami');
        break;
      } catch (e) {
        if (Date.now() >= end) throw e;
        await sleep(100);
      }
    }
    mkdirSync(writer);
    prepare(writer);
    const marker = join(writer, 'marker.txt');
    writeFileSync(marker, 'one');
    cli(writer, 'init', url, '-m', 'Initial revision');
    function advance() {
      writeFileSync(marker, 'two');
      return cli(writer, 'commit', '-m', 'Advance main');
    }
    function identity(name, grant, scopes) {
      const { token } = cli(writer, 'admin', 'agent', 'create', name, '--owner', 'admin',
        '--grant', 'game=' + grant, '--with-token', '--scope', scopes);
      const path = join(dir, name + '.token');
      writeFileSync(path, token.token, { mode: 0o600, flag: 'wx' });
      return path;
    }
    const reader = identity('smelter-reader', 'read', 'read');
    function useShelfWriter() {
      env.LODE_TOKEN_FILE = identity('smelter-shelf', 'write', 'read,shelve');
    }
    function checkShelf() {
      useShelfWriter();
      writeFileSync(marker, 'three');
      const { shelf } = cli(writer, 'shelve', '-m', 'v1');
      for (const version of [2, 3]) {
        writeFileSync(marker, 'test-' + version);
        const updated = cli(writer, 'shelve', '--update', String(shelf), '-m', 'v' + version);
        assert.equal(updated.version, version);
      }
      const applied = cli(writer, 'unshelve', String(shelf));
      assert.equal(applied.version, 3);
      assert.notEqual(applied.version, 2);
      assert.equal(readFileSync(marker, 'utf8'), 'test-3');
    }
    return { url, branch: 'main', env: { ...env, LODE_TOKEN_FILE: reader },
      advance, cleanup, cli, writer, checkShelf, identity, useShelfWriter };
  } catch (e) {
    await cleanup();
    throw e;
  }
}

if (import.meta.main) {
  const dir = mkdtempSync(join(tmpdir(), 'smelter-lode-'));
  try {
    const { cli, url, writer, advance, cleanup, checkShelf } = await setupLode(join(dir, 'depot'));
    try {
      const rev = cli(writer, 'log', '--depot', 'game', '--branch', 'main', '-n', '1').revisions[0].rev;
      const next = advance().rev;
      assert.ok(next > rev);
      const checkout = join(dir, 'checkout');
      assert.equal(cli(dir, 'checkout', url, checkout).rev, next);
      assert.equal(cli(checkout, 'update', '--rev', String(rev)).rev, rev);
      assert.equal(cli(checkout, 'status').summary.changed, 0);
      assert.equal(readFileSync(join(checkout, 'marker.txt'), 'utf8'), 'one');
      assert.throws(() => cli(checkout, 'update', '--rev', '999999'), /not_found/);
      checkShelf();
      console.log('Lode exact revision, missing revision and changed shelf version verified');
    } finally { await cleanup(); }
  } finally { rmSync(dir, { recursive: true, force: true, maxRetries: 5 }); }
}
