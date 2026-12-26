import { spawn, execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { isAbsolute, join, resolve } from 'node:path';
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

export async function freePort() {
  const socket = createServer().listen(0, '127.0.0.1');
  await once(socket, 'listening');
  const { port } = socket.address();
  socket.close();
  await once(socket, 'close');
  return port;
}

// MSBuild nests compiler probes below the job directory. Node also has to
// launch installed EXEs below a 64-character version directory. Use a short
// per-user root on Windows without changing TEMP/TMP for child tools.
export function testDirectory(prefix) {
  const local = process.platform === 'win32' && process.env.LOCALAPPDATA;
  const temp = tmpdir();
  const root = local && isAbsolute(local) && local.length < temp.length ? local : temp;
  return mkdtempSync(join(root, prefix));
}

export async function setup(provision) {
  const { values } = parseArgs({ options: {
    'bin-dir': { type: 'string' }, vcs: { type: 'string', default: 'git' },
  } });
  const dirBin = resolve(values['bin-dir'] ?? join(import.meta.dirname, '..', 'target', 'debug'));
  const file = name => name + (process.platform === 'win32' ? '.exe' : '');
  const listen = '127.0.0.1:' + await freePort();
  const serverUrl = 'https://' + listen;
  const dir = testDirectory('sm test ');
  let installation;
  const bin = name => installation?.programs[name] ?? join(dirBin, file(name));
  let serverDir = join(dir, 'server');
  let agentDir = join(dir, 'agent');
  const children = new Set();

  function cli(...args) {
    const output = execFileSync(bin('smelter'), [
      '--data-dir', serverDir, '--server', serverUrl, '--json', ...args,
    ], { cwd: dir, timeout: 20000, encoding: 'utf8', maxBuffer: 8 * 1024 * 1024, windowsHide: true,
      stdio: ['ignore', 'pipe', 'pipe'] });
    return output.trim() ? JSON.parse(output) : null;
  }

  function start(name, args, executable = bin(name)) {
    const child = spawn(executable, args, { cwd: dir, stdio: 'inherit', windowsHide: true });
    children.add(child);
    child.once('exit', () => children.delete(child));
    return child;
  }

  async function startServer(executable, extra = []) {
    const child = start('smelter', ['--data-dir', serverDir, 'serve', '--listen', listen, ...extra], executable);
    await once(child, 'spawn');
    await until(() => {
      if (!children.has(child)) throw Error('Server exited before accepting connections');
      try { return cli('list'); } catch { return false; }
    }, 15000);
    return child;
  }

  function startAgent(label, extra = [], executable, endpoint = serverUrl) {
    const instance = installation?.agents[label || 'trusted'];
    const data = instance?.data ?? (label ? join(dir, 'agent-' + label) : agentDir);
    const args = ['--server', endpoint, '--data-dir', data, '--ca', join(serverDir, 'cert.pem'), ...extra];
    if (label) args.push('--label', label);
    if (!existsSync(join(data, 'agent.json'))) {
      const file = join(dir, (label || 'enrollment') + '.token');
      cli('token', '--out', file);
      args.push('--token-file', file);
    }
    return start('smelter-agent', args, executable ?? instance?.path);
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
    if (provision) {
      installation = provision({dir, dirBin, file});
      serverDir = installation.serverDir;
      agentDir = installation.agents.trusted.data;
    }
    cli('init');
    return { dir, serverDir, agentDir, serverUrl, bin, cli, startServer, startAgent, stop, cleanup,
      installMs: installation?.installMs, vcs: values.vcs };
  } catch (error) {
    await cleanup();
    throw error;
  }
}
