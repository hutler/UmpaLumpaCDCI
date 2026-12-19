// Linux only. Compile the shelved source itself, using a local Docker image ID.
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { readdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { setup, until } from './harness.mjs';
import { setupLode } from './lode.mjs';

assert.equal(process.platform, 'linux', 'The shelf build test requires Linux and Docker');
const image = process.env.SMELTER_COMPILER_IMAGE ?? '';
assert.match(image, /^sha256:[a-f0-9]{64}$/, 'Set SMELTER_COMPILER_IMAGE to a local GCC image ID');

// The expected output lives only in main.c. A checkout of the base revision
// or a stale export from the previous review must produce a different result.
const program = value => `#include <stdio.h>\nint main(void) { puts("${value}"); return 0; }\n`;
const compile = `
  test "$(id -u)" != 0
  test "$(pwd)" = /work
  test "$(ls /sys/class/net)" = lo
  test ! -e /var/run/docker.sock
  test ! -e .smelter-sync
  test ! -e source/.lode
  test -z "$LODE_TOKEN_FILE$LODE_TOKEN$SMELTER_SECRET_CANARY$GITHUB_TOKEN"
  grep -Eq '^CapEff:[[:space:]]+0+$' /proc/self/status
  grep -Eq '^NoNewPrivs:[[:space:]]+1$' /proc/self/status
  awk '$2 == "/" && $4 ~ /^ro(,|$)/ {ok=1} END {exit !ok}' /proc/mounts
  gcc -Wall -Werror source/main.c -o shelf-app
  ./shelf-app
`;

const h = await setup();
const { cli, dir, serverDir } = h;
const save = (name, data) => writeFileSync(join(serverDir, name), JSON.stringify(data), { mode: 0o600 });
const check = 'smelter/compile';
const agent = label => until(() => cli('queue').agents.find(a => a.labels.includes(label)));
let depot;
try {
  depot = await setupLode(join(dir, 'depot'), path => writeFileSync(join(path, 'main.c'), program('BASE')));
  Object.assign(process.env, depot.env);
  process.env.SMELTER_SECRET_CANARY = randomBytes(16).toString('hex');
  const { writer, env, identity } = depot;
  const api = env.LODE_SERVER, read_token_file = env.LODE_TOKEN_FILE;
  const token_file = identity('shelf-compiler', 'read', 'checks');
  save('publishers.json', [{ id: 'report', provider: 'lode', api, token_file, read_token_file }]);
  writeFileSync(join(serverDir, 'hook.secret'), randomBytes(32).toString('hex'), { mode: 0o600 });
  save('events.json', { triggers: [{
    id: 'shelf', kind: 'lode_shelf', repository: 'game', source: 'source', branch: 'main',
    api, file: 'review.yml', publisher: 'report', check, read_token_file,
    secret_file: 'hook.secret', poll_secs: 1,
  }] });
  save('review.yml', {
    version: 1,
    sources: [{ kind: 'lode', url: depot.url, branch: 'main', path: 'source' }],
    jobs: { compile: { command: ['/bin/sh', '-ec', compile] } },
  });

  await h.startServer();
  h.startAgent('trusted');
  const trusted = await agent('trusted');
  assert.equal(trusted.isolation, false);
  depot.useShelfWriter();

  let shelf, isolated;
  const status = (version, state) => until(() => {
    const { checks } = depot.cli(writer, 'checks', shelf + '@' + version);
    return checks.find(c => c.name === check && c.state === state);
  }, 60000);
  for (const version of [1, 2]) {
    const expected = 'SHELF_V' + version;
    writeFileSync(join(writer, 'main.c'), program(expected));
    const args = version === 1 ? [] : ['--update', String(shelf)];
    const submitted = depot.cli(writer, 'shelve', ...args, '-m', 'Compile revision ' + version);
    shelf ??= submitted.shelf;
    assert.equal(submitted.version, version);
    const pipeline = await until(() => cli('pipelines').find(p => {
      const ref = p.plan.sources[0]?.shelf;
      return ref?.id === shelf && ref.version === version;
    }));
    assert.equal(pipeline.plan.isolated, true);
    if (version === 1) {
      await status(version, 'pending');
      const queued = cli('queue').waiting.find(job => job.run_id === pipeline.runs[0].run_id);
      assert.deepEqual(queued?.reasons, ['isolation']);
      console.log('Shelf queued for isolation with only the trusted worker connected.');
      h.startAgent('isolated', ['--isolation-image', image]);
      isolated = await agent('isolated');
      assert.ok(isolated.isolation && isolated.id !== trusted.id);
    }

    const job = await until(() => {
      const run = cli('details', pipeline.pipeline_id).runs[0];
      return ['succeeded', 'failed', 'lost', 'cancelled'].includes(run.status) && run;
    }, 90000);
    const output = cli('logs', job.run_id).text.trim();
    assert.equal(job.status, 'succeeded', job.reason || output);
    assert.equal(job.agent_id, isolated.id);
    assert.equal(job.capabilities.isolation, true);
    assert.equal(job.exit_code, 0);
    assert.equal(output, expected);
    const report = await status(version, 'success');
    assert.ok(report.summary.includes(pipeline.pipeline_id));
    console.log('Isolated shelf', shelf + '@' + version, 'compiled and ran:', output, 'Check passed.');
  }
  await until(() => readdirSync(join(dir, 'agent-isolated', 'work')).length === 0);
} finally {
  try { await depot?.cleanup(); } finally { await h.cleanup(); }
}
