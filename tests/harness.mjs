import { spawn, execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { createServer } from 'node:net';
import { once } from 'node:events';
import { setTimeout as sleep } from 'node:timers/promises';
import { parseArgs } from 'node:util';

export async function until(fn, timeoutMs = 30000) {
  const end = Date.now() + timeoutMs;
  do {
    const result = await fn();
    if (result) return result;
    await sleep(100);
  } while (Date.now() < end);
  throw Error('Timed out waiting for ' + fn.toString());
}

async function freePort() {
  const socket = createServer().listen(0, '127.0.0.1');
  await once(socket, 'listening');
  const { port } = socket.address();
  socket.close();
  await once(socket, 'close');
  return port;
}

export async function setup() {
  const { values } = parseArgs({ options: {
    'bin-dir': { type: 'string' }, vcs: { type: 'string', default: 'git' },
  } });
  const dirBin = resolve(values['bin-dir'] ?? join(import.meta.dirname, '..', 'target', 'debug'));
  const bin = name => join(dirBin, name + (process.platform === 'win32' ? '.exe' : ''));
  const listen = '127.0.0.1:' + await freePort();
  const serverUrl = 'https://' + listen;
  const dir = mkdtempSync(join(tmpdir(), 'smelter test '));
  const serverDir = join(dir, 'server');
  const agentDir = join(dir, 'agent');
  const children = new Set();

  function cli(...args) {
    const output = execFileSync(bin('smelter'), [
      '--data-dir', serverDir, '--server', serverUrl, '--json', ...args,
    ], { cwd: dir, timeout: 20000, encoding: 'utf8', maxBuffer: 8 * 1024 * 1024, windowsHide: true,
      stdio: ['ignore', 'pipe', 'pipe'] });
    return output.trim() ? JSON.parse(output) : null;
  }

  function start(name, args) {
    const child = spawn(bin(name), args, { cwd: dir, stdio: 'inherit', windowsHide: true });
    children.add(child);
    child.once('exit', () => children.delete(child));
    return child;
  }

  async function startServer() {
    const child = start('smelter', ['--data-dir', serverDir, 'serve', '--listen', listen]);
    await once(child, 'spawn');
    await until(() => {
      if (!children.has(child)) throw Error('Server exited before accepting connections');
      try { return cli('list'); } catch { return false; }
    }, 15000);
    return child;
  }

  function startAgent(label, extra = []) {
    const data = label ? join(dir, 'agent-' + label) : agentDir;
    const args = ['--server', serverUrl, '--data-dir', data, '--ca', join(serverDir, 'cert.pem'), ...extra];
    if (label) args.push('--label', label);
    if (!existsSync(join(data, 'agent.json'))) {
      const file = join(dir, (label || 'enrollment') + '.token');
      cli('token', '--out', file);
      args.push('--token-file', file);
    }
    return start('smelter-agent', args);
  }

  async function stop(child) {
    if (!children.has(child)) return;
    child.kill('SIGTERM');
    try {
      await until(() => !children.has(child), 5000);
    } catch {
      child.kill('SIGKILL');
      await until(() => !children.has(child), 5000);
    }
  }

  async function cleanup() {
    await Promise.all([...children].map(stop));
    rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  }

  try {
    cli('init');
    return { dir, serverDir, agentDir, serverUrl, bin, cli, startServer, startAgent, stop, cleanup, vcs: values.vcs };
  } catch (error) {
    await cleanup();
    throw error;
  }
}
