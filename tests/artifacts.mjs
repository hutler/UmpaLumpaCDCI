// End-to-end artifact and MCP checks. No external VCS or server required.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { request } from 'node:https';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { setup, until } from './harness.mjs';

const { dir, serverDir, serverUrl, agentDir, bin, cli, startServer, startAgent, stop, cleanup } = await setup();

function call(path, token, method = 'GET') {
  return new Promise((resolve, reject) => {
    const req = request(new URL('/api/v1/' + path, serverUrl), {
      ca: readFileSync(join(serverDir, 'cert.pem')), method, agent: false,
      headers: token ? { Authorization: 'Bearer ' + token } : {},
    }, res => {
      const blocks = [];
      res.on('data', chunk => blocks.push(chunk));
      res.on('end', () => resolve({ status: res.statusCode, data: Buffer.concat(blocks) }));
      res.on('error', reject);
    });
    req.setTimeout(15000, () => req.destroy(new Error('API timed out')));
    req.on('error', reject);
    req.end();
  });
}

function mcp(run, pipeline, artifacts) {
  // The client must operate without a copy of the server's admin token or key.
  const data = join(dir, 'reader');
  mkdirSync(data);
  for (const file of ['reader.token', 'cert.pem']) copyFileSync(join(serverDir, file), join(data, file));
  const get = (name, args) => ({ method: 'tools/call', params: { name, arguments: args } });
  const commands = [
    { method: 'initialize', params: {
      protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'test', version: '1' },
    } },
    { method: 'notifications/initialized' },
    { method: 'tools/list' },
    get('list_runs', {}),
    get('get_run', { run_id: run.run_id }),
    get('get_log', { run_id: run.run_id, offset: 0 }),
    get('list_artifacts', { run_id: run.run_id }),
    get('get_pipeline', { pipeline_id: pipeline }),
    get('cancel', { run_id: run.run_id }),
  ];
  const input = commands.map((cmd, i) => JSON.stringify({
    jsonrpc: '2.0', ...(cmd.method.startsWith('notifications/') ? {} : { id: i }), ...cmd,
  })).join('\n') + '\n';
  const lines = execFileSync(bin('smelter'), ['--data-dir', data, '--server', serverUrl, 'mcp'],
    { input, encoding: 'utf8', windowsHide: true, timeout: 20000 }).trim().split('\n').map(s => JSON.parse(s));
  assert.deepEqual(lines.map(r => r.id), [0, 2, 3, 4, 5, 6, 7, 8]);
  assert.equal(lines[0].result.protocolVersion, '2025-11-25');
  assert.ok(lines[1].result.tools.every(tool => tool.annotations.readOnlyHint));
  const value = i => JSON.parse(lines[i].result.content[0].text);
  assert.ok(value(2).some(r => r.run_id === run.run_id));
  assert.equal(value(3).status, 'succeeded');
  assert.match(value(4).text, /packed/);
  assert.deepEqual(value(5), artifacts);
  assert.equal(value(6).pipeline_id, pipeline);
  assert.equal(lines.at(-1).error.code, -32602);
}

try {
  await startServer();
  const worker = startAgent();
  const file = join(dir, 'smelter.yml');
  const path = 'build/asset binary.bin';
  const data = Buffer.alloc(3 * 1024 * 1024 + 11, 0xa5);
  const digest = createHash('sha256').update(data).digest('hex');
  const producer = 'const fs=require("node:fs");fs.mkdirSync("build");'
    + 'fs.writeFileSync(' + JSON.stringify(path) + ',Buffer.alloc(' + data.length + ',0xa5));'
    + 'console.log("packed");';
  const pack = { command: [process.execPath, '-e', producer], artifacts: [path] };
  writeFileSync(file, JSON.stringify({ version: 1, jobs: {
    pack, incomplete: {
      command: [process.execPath, '-e', producer.replace('0xa5','0x5a')],
      artifacts: [path, 'missing.bin'],
    },
  } }));
  const pipeline = cli('pipeline', file);
  const finished = await until(() => {
    const { runs } = cli('details', pipeline.pipeline_id);
    return runs.every(r => !['queued', 'running', 'cancelling'].includes(r.status)) && runs;
  }, 60000);
  const run = finished.find(r => r.name === 'pack');
  const missing = finished.find(r => r.name === 'incomplete');
  assert.equal(run.status, 'succeeded', run.reason);
  assert.equal(missing.status, 'failed');
  assert.match(missing.reason, /missing or invalid artifact: missing\.bin/);
  assert.deepEqual(cli('artifacts', missing.run_id), []);
  const incompleteHash = createHash('sha256').update(Buffer.alloc(data.length,0x5a)).digest('hex');
  assert.ok(!existsSync(join(serverDir,'artifacts',incompleteHash)));
  const db = new DatabaseSync(join(serverDir,'smelter.db'),{readOnly:true});
  try {
    assert.equal(db.prepare('SELECT count(*) n FROM artifacts WHERE run_id=?').get(missing.run_id).n,0);
  } finally { db.close(); }
  await stop(worker);
  const preview=JSON.parse(execFileSync(bin('smelter-agent'),[
    '--data-dir',agentDir,'cleanup','--keep-last','0','--max-work-bytes','0',
  ],{encoding:'utf8',windowsHide:true}));
  const entry=preview.entries.find(e=>e.name===missing.attempt_id);
  assert.equal(entry.state,'candidate');
  assert.equal(entry.bytes,data.length);
  assert.ok(existsSync(join(agentDir,'work',missing.attempt_id,path)));
  const artifacts = cli('artifacts', run.run_id);
  assert.deepEqual(artifacts, [{
    run_id: run.run_id, job_id: run.job_id, attempt_id: run.attempt_id, path, sha256: digest, size: data.length,
  }]);
  const reader = readFileSync(join(serverDir, 'reader.token'), 'utf8').trim();
  const endpoint = 'runs/' + run.run_id + '/artifact?path=' + encodeURIComponent(path);
  const download = await call(endpoint, reader);
  assert.equal(download.status, 200);
  assert.ok(data.equals(download.data));
  assert.equal((await call(endpoint, null)).status, 401);
  assert.equal((await call('tokens', reader, 'POST')).status, 403);
  assert.equal((await call('runs/' + run.run_id + '/cancel', reader, 'POST')).status, 403);
  assert.equal((await call('attempts/' + run.attempt_id + '/artifact?path=file', reader, 'PUT')).status, 401);
  mcp(run, pipeline.pipeline_id, artifacts);
  const out = join(dir, 'downloaded archive.bin');
  const downloadCLI = target => cli('download', run.run_id, path, '--out', target);
  assert.deepEqual(downloadCLI(out), { run_id: run.run_id, path, out, sha256: digest, size: data.length });
  assert.ok(readFileSync(out).equals(data));
  writeFileSync(out, 'existing file');
  assert.throws(() => downloadCLI(out), /already exists/);
  assert.equal(readFileSync(out, 'utf8'), 'existing file');
  data[0] ^= 1;
  writeFileSync(join(serverDir, 'artifacts', digest), data);
  const corrupted = await call(endpoint, reader);
  assert.equal(corrupted.status, 500);
  assert.ok(corrupted.data.length < 100);
  const rejected = join(dir, 'rejected.bin');
  assert.throws(() => downloadCLI(rejected));
  assert.ok(!existsSync(rejected));
  console.log('Streamed artifact, CLI download, incomplete job, read-only MCP, authorization and corruption checks passed');
} finally {
  await cleanup();
}
