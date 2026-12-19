// Author-side test host. Only run this on trusted code. Node vm is NOT an isolation boundary.
import assert from 'node:assert/strict'
import { readFileSync, mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { runInNewContext } from 'node:vm'
import Ajv from 'ajv/dist/2020.js'

const fixture = file => JSON.parse(readFileSync(new URL('../docs/extensions/v1/' + file + '.json', import.meta.url)))
const valid = new Ajv({ strict: true }).compile(fixture('contract.schema'))
const hash = data => createHash('sha256').update(data).digest('hex')
const bridge = readFileSync(new URL('bridge.js', import.meta.url), 'utf8')
function verify(dir) {
  const manifest = JSON.parse(readFileSync(join(dir, 'manifest.json')))
  assert(valid(manifest) && manifest.manifest_version === 1 && manifest.wire.includes(1), 'manifest or version')
  const module = readFileSync(join(dir, 'module.js'))
  assert(module.length <= 65536 && hash(module) === manifest.identity.sha256, 'module digest')
  const { kind } = manifest.identity
  const [base, , sample] = fixture(kind).valid
  const { artifact, operation } = sample.input
  const receipt = { remote_id: operation, sha256: artifact?.sha256 }
  const { revision, tree_sha256 } = sample.input
  for (const action of manifest.actions) {
    const required = action === 'prepare' ? [action, 'publish'] : [action]
    const hello = { ...base, required }
    const call = structuredClone(sample)
    call.action = action
    let resources = {}
    if (action === 'preview') delete call.input.operation
    if (action === 'prepare') call.input.intent = 'publish'
    if (['verify', 'rollback'].includes(action)) call.input.remote_id = operation
    if (['verify', 'reconcile'].includes(action)) resources = receipt
    if (action === 'resolve') call.input = { source: 'assets', ref: 'qa' }
    if (kind === 'source') resources = { revision, tree_sha256 }
    if (action === 'run') {
      call.input.recipe = 'uppercase'
      resources = { text: 'Smelter' }
    }
    if (action === 'parse') resources = { text: '{"passed":2,"failed":1,"skipped":0}' }
    const cancel = { type: 'cancel', reason: 'operator', request: hello.request }
    assert(valid(hello) && valid(call) && valid(cancel))
    const exchange = frame => JSON.parse(runInNewContext(
      module.toString() + '\n' + bridge + '\n' +
      'const c = connect(...JSON.parse(payload)); JSON.stringify([c.ready, c.receive(...JSON.parse(args)),c.progress])',
      { WebAssembly: undefined, console: undefined, payload: JSON.stringify([manifest, hello]), args: JSON.stringify([frame, resources]) },
      { timeout: 1000, microtaskMode: 'afterEvaluate' }))
    const [ready, reply, progress] = exchange(call)
    let last = 0
    for (const msg of progress) {
      assert(valid(msg) && msg.type === 'progress' && msg.request === hello.request && msg.percent >= last)
      last = msg.percent
    }
    assert(valid(ready) && ready.type === 'ready' && ready.request === hello.request)
    assert.deepEqual(ready.identity, manifest.identity)
    assert.deepEqual(ready.supports, manifest.actions)
    assert.deepEqual(exchange(cancel)[1], { type: 'error', request: hello.request, code: 'cancelled' })
    assert.equal(reply.request, hello.request)
    assert.equal(reply.action, action)
    if (action === 'run') {
      const { files, exit_code, ...extra } = reply.output
      assert.deepEqual(extra, {})
      reply.output = { exit_code, outputs: Object.entries(files).map(([name, text]) =>
        ({ name, bytes: Buffer.byteLength(text), sha256: hash(text) })) }
    }
    assert(valid(reply) && reply.type === 'result' && Buffer.byteLength(JSON.stringify(reply)) <= 65536, action)
    if (reply.output.sha256) assert.equal(reply.output.sha256, artifact.sha256)
    if (action === 'sync') assert.deepEqual(reply.output, resources)
    if (action === 'parse') assert.deepEqual(reply.output.evidence, [call.input.report])
    assert(!valid({ ...reply, unknown: true }))
  }
  console.log(manifest.identity.id, manifest.identity.version, 'wire 1 OK', manifest.actions.join(', '), 'cancel')
}
if (process.argv[2]) verify(process.argv[2])
else {
  const dir = mkdtempSync(join(tmpdir(), 'smelter-sdk-'))
  try {
    for (const kind of ['delivery', 'source', 'step', 'report']) {
      const out = join(dir, kind)
      execFileSync(process.execPath, ['package.mjs', kind, 'example.' + kind, '1.0.0', 'examples/' + kind + '.js', out],
        { cwd: fileURLToPath(new URL('.', import.meta.url)) })
      verify(out)
    }
  } finally { rmSync(dir, { recursive: true, force: true }) }
}
