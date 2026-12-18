// Real detached release signatures; all installation directories, keys and
// jobs are disposable. No system service or user profile setting is changed.
import assert from 'node:assert/strict';
import { spawn, execFileSync } from 'node:child_process';
import { createServer } from 'node:net';
import { request } from 'node:https';
import { once } from 'node:events';
import { generateKeyPairSync, sign, randomBytes } from 'node:crypto';
import {
  appendFileSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { parseArgs } from 'node:util';
import { until } from './harness.mjs';

const { values } = parseArgs({ options: { 'bin-dir': { type: 'string' } } });
const bin = resolve(values['bin-dir'] ?? join(import.meta.dirname, '../target/debug'));
const signer = resolve(import.meta.dirname, '../scripts/sign-release.mjs');
const file = (name) => name + (process.platform === 'win32' ? '.exe' : '');
const opts = { windowsHide: true, encoding: 'utf8', timeout: 30000, stdio: ['ignore', 'pipe', 'pipe'] };
const call = (exe, ...args) => execFileSync(exe, args, opts).trim();
const release = (...args) => call(process.execPath, signer, ...args);
const temp = mkdtempSync(join(tmpdir(), 'smelter install '));
const server = join(temp, 'server'),
  agent = join(temp, 'agent'),
  publisher = join(temp, 'publisher');
const serverData = join(server, 'data'),
  agentData = join(agent, 'data');
const updater = file('smelter-setup');
const control = (root, cmd, ...args) => call(join(root, updater), cmd, root, ...args);
const active = (root) => control(root, 'path');
const children = new Set();

function pack(dir) {
  mkdirSync(dir);
  for (const name of ['smelter', 'smelter-agent', 'smelter-game', 'smelter-setup']) {
    copyFileSync(join(bin, file(name)), join(dir, file(name)));
  }
}

function start(exe, ...args) {
  const p = spawn(exe, args, { windowsHide: true, stdio: 'inherit' });
  children.add(p);
  p.once('exit', () => children.delete(p));
  return p;
}

async function stop(child) {
  if (!children.has(child)) return;
  child.kill('SIGTERM');
  await until(() => !children.has(child), 10000);
}

function rejects(pattern, fn) {
  assert.throws(fn, (e) => pattern.test(e.stderr));
}

async function incompatible(origin, ca) {
  const identity = JSON.parse(readFileSync(join(agentData, 'agent.json'), 'utf8'));
  return new Promise((resolve, reject) => {
    const req = request(
      origin + '/api/v1/agent',
      {
        ca: readFileSync(ca),
        agent: false,
        headers: {
          authorization: 'Bearer ' + identity.token,
          upgrade: 'websocket',
          connection: 'upgrade',
          'sec-websocket-version': '13',
          'sec-websocket-key': randomBytes(16).toString('base64'),
          'x-smelter-protocol': '99',
        },
      },
      (res) => {
        res.resume();
        resolve(res.statusCode);
      },
    );
    req.on('upgrade', (_, socket) => {
      socket.destroy();
      reject(Error('incompatible handshake accepted'));
    });
    req.on('error', reject);
    req.setTimeout(5000, () => req.destroy(Error('handshake timed out')));
    req.end();
  });
}

try {
  const first = join(temp, 'first'),
    second = join(temp, 'second'),
    key = join(temp, 'test.key');
  const publicKey = release('keygen', key).split(' ').at(-1);
  assert.match(publicKey, /^[a-f0-9]{64}$/);
  pack(first);
  pack(second);
  release('sign', key, first);
  release('sign', key, second);
  const install = (root, component, trust = publicKey) =>
    call(join(first, updater), 'install', root, '--component', component, '--key', trust, '--package', first);
  rejects(/invalid release signature/, () => install(agent, 'agent', '00'.repeat(32)));
  assert.ok(!existsSync(agent));
  const begin = performance.now();
  install(server, 'server');
  install(agent, 'agent');
  const installMs = Math.round(performance.now() - begin);
  install(publisher, 'publisher');
  assert.match(call(active(publisher), '--version'), /^smelter /);
  assert.match(call(control(agent, 'path', '--game'), '--version'), /^smelter-game /);
  const original = active(agent),
    originalServer = active(server);
  const socket = createServer().listen(0, '127.0.0.1');
  await once(socket, 'listening');
  const listen = '127.0.0.1:' + socket.address().port,
    origin = 'https://' + listen;
  socket.close();
  await once(socket, 'close');
  let cliPath = originalServer;
  const cli = (...args) => call(cliPath, '--data-dir', serverData, '--server', origin, '--json', ...args);
  const serve = async () => {
    cliPath = active(server);
    const p = start(cliPath, '--data-dir', serverData, 'serve', '--listen', listen);
    await until(() => {
      if (!children.has(p)) throw Error('server exited early');
      try {
        cli('list');
        return true;
      } catch {
        return false;
      }
    });
    return p;
  };
  const cert = join(serverData, 'cert.pem');
  const enroll = join(temp, 'enroll.token');
  const work = () =>
    start(
      active(agent),
      '--server',
      origin,
      '--data-dir',
      agentData,
      '--ca',
      cert,
      ...(!existsSync(join(agentData, 'agent.json')) ? ['--token-file', enroll] : []),
    );
  const done = async (id) =>
    until(() => {
      const r = JSON.parse(cli('status', id));
      return r.status === 'succeeded' && r;
    });
  cli('init');
  let s = await serve();
  // Keep the signing tool in sync with the on-disk database format.
  const db = new DatabaseSync(join(serverData, 'smelter.db'), { readOnly: true });
  try {
    const schema = JSON.parse(readFileSync(join(first, 'release.json'), 'utf8')).schema;
    assert.equal(db.prepare('PRAGMA user_version').get().user_version, schema);
  } finally {
    db.close();
  }
  cli('token', '--out', enroll);
  const gate = join(temp, 'finish');
  const task =
    'const fs=require("node:fs"); const timer=setInterval(()=>{if(fs.existsSync(process.argv[1])) clearInterval(timer)},100)';
  const running = JSON.parse(cli('run', '--', process.execPath, '-e', task, gate)).run_id;
  const startTime = performance.now();
  let a = work();
  await until(() => JSON.parse(cli('status', running)).status === 'running');
  console.log(
    'Install server + worker (ms)',
    installMs,
    'enrollment to first assignment (ms)',
    Math.round(performance.now() - startTime),
  );
  assert.equal(await incompatible(origin, cert), 409);
  for (const root of [server, agent]) {
    rejects(/installation in use/, () => control(root, 'update', '--package', second));
    rejects(/installation in use/, () => control(root, 'rollback'));
  }
  writeFileSync(gate, 'ok');
  const originalRun = await done(running);
  assert.ok(originalRun.agent_id && originalRun.attempt_id);
  await stop(a);
  await stop(s);

  const update = () => control(agent, 'update', '--package', second);
  const manifest = join(second, 'release.json');
  const old = readFileSync(manifest);
  appendFileSync(manifest, ' ');
  rejects(/invalid release signature/, update);
  writeFileSync(manifest, old);
  const binary = join(second, file('smelter-agent'));
  appendFileSync(binary, 'corrupt');
  rejects(/digest mismatch/, update);
  assert.equal(active(agent), original);
  copyFileSync(join(first, file('smelter-agent')), binary);

  // A valid signature alone cannot override the wire version check.
  const isolated = join(temp, 'protocol');
  const keys = generateKeyPairSync('ed25519');
  const pub = Buffer.from(keys.publicKey.export({ format: 'jwk' }).x, 'base64url').toString('hex');
  const signedManifest = (changes) => {
    const bytes = Buffer.from(JSON.stringify({ ...JSON.parse(old), ...changes }));
    writeFileSync(join(first, 'release.json'), bytes);
    writeFileSync(join(first, 'release.sig'), sign(null, bytes, keys.privateKey));
  };
  signedManifest({ protocol: '99' });
  rejects(/incompatible protocol/, () => install(isolated, 'agent', pub));
  signedManifest({ platform: 'unknown' });
  rejects(/incompatible platform/, () => install(isolated, 'agent', pub));
  assert.ok(!existsSync(isolated));
  signedManifest({ build: 1 });
  install(isolated, 'server', pub);
  signedManifest({ build: 2, schema: 100 });
  rejects(/database schema change/, () => control(isolated, 'update', '--package', first));
  rejects(/no previous release/, () => control(isolated, 'rollback'));

  update();
  control(server, 'update', '--package', second);
  assert.notEqual(active(agent), original);
  assert.notEqual(active(server), originalServer);
  rejects(/replayed/, update);
  for (const phase of ['updated', 'rollback']) {
    s = await serve();
    a = work();
    const id = JSON.parse(cli('run', '--', process.execPath, '-v')).run_id;
    assert.equal((await done(id)).agent_id, originalRun.agent_id);
    assert.equal(JSON.parse(cli('status', running)).attempt_id, originalRun.attempt_id);
    await stop(a);
    await stop(s);
    if (phase === 'updated') {
      const current = active(agent);
      appendFileSync(original, 'corrupt');
      rejects(/digest mismatch/, () => control(agent, 'rollback'));
      assert.equal(active(agent), current);
      copyFileSync(binary, original);
      control(agent, 'rollback');
      control(server, 'rollback');
      assert.equal(active(agent), original);
      assert.equal(active(server), originalServer);
      rejects(/replayed/, update);
    }
  }
  console.log('Signed install, incompatible protocol, live lock, damaged update and rollback verified.');
} finally {
  await Promise.all([...children].map(stop));
  rmSync(temp, { recursive: true, force: true, maxRetries: 5 });
}
