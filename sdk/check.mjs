// Author-side test host. Only run this on trusted code. Node vm is NOT an isolation boundary.
import assert from 'node:assert/strict'
import { readFileSync, mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { execFileSync } from 'node:child_process'
import { createHash, randomUUID } from 'node:crypto'
import { runInNewContext } from 'node:vm'
import Ajv from 'ajv/dist/2020.js'

const fixture = file => JSON.parse(readFileSync(new URL('../docs/extensions/v1/' + file + '.json', import.meta.url)))
const valid = new Ajv({ strict: true }).compile(fixture('contract.schema'))
const hash = data => createHash('sha256').update(data).digest('hex')
const bridge = readFileSync(new URL('bridge.js', import.meta.url), 'utf8')
function frame(value, label) {
  const json = JSON.stringify(value)
  assert(Buffer.byteLength(json) <= 65536, label + ' exceeds the 65536-byte frame limit')
}
function stepOutput({ files, exit_code, ...extra }) {
  assert.deepEqual(extra, {})
  assert(files && typeof files === 'object' && !Array.isArray(files), 'files must be an object')
  const outputs = Object.entries(files).map(([name, text]) => {
    assert(typeof text === 'string' && text.isWellFormed(), 'step output must be UTF-8 text')
    const bytes = Buffer.byteLength(text)
    if (exit_code === 0) {
      assert(!/^(con|prn|aux|nul|com[0-9]|lpt[0-9])$/i.test(name), 'reserved step output name')
      assert(bytes <= 16384, 'step output exceeds 16384 UTF-8 bytes')
    }
    return { name, bytes, sha256: hash(text) }
  })
  return { exit_code, outputs }
}
function verify(dir) {
  const spec = readFileSync(join(dir, 'manifest.json'))
  assert(spec.length <= 65536, 'manifest too large')
  const decode = bytes => new TextDecoder('utf-8', { fatal: true }).decode(bytes)
  const manifest = JSON.parse(decode(spec))
  assert(valid(manifest) && manifest.manifest_version === 1 && manifest.wire.includes(1), 'manifest or version')
  const module = readFileSync(join(dir, 'module.js'))
  assert(module.length && module.length <= 65536 && hash(module) === manifest.identity.sha256, 'module digest')
  const code = decode(module)
  const { kind } = manifest.identity
  const [base, , sample] = fixture(kind).valid
  // A hard-coded receipt copied from the wire example must not pass publish.
  if (kind === 'delivery') sample.input.operation = randomUUID()
  const { artifact, operation } = sample.input
  const receipt = { remote_id: operation, sha256: artifact?.sha256 }
  const { revision, tree_sha256 } = sample.input
  function exercise(action, absent = false) {
    const required = action === 'prepare' ? [action, 'publish'] : [action]
    const hello = { ...base, required }
    const call = structuredClone(sample)
    call.action = action
    let resources = {}
    if (action === 'preview') delete call.input.operation
    if (action === 'prepare') call.input.intent = 'publish'
    if (['verify', 'rollback'].includes(action)) call.input.remote_id = operation
    if (['verify', 'reconcile'].includes(action)) resources = absent ? { remote_id: null, sha256: null } : receipt
    if (action === 'resolve') call.input = { source: 'assets', ref: 'qa' }
    if (kind === 'source') resources = { revision, tree_sha256 }
    if (action === 'run') {
      call.input.recipe = 'uppercase'
      resources = { text: 'Smelter' }
    }
    if (action === 'parse') resources = { text: '{"passed":2,"failed":1,"skipped":0}' }
    if (action === 'run' || action === 'parse') {
      const input = action === 'run' ? call.input.input : call.input.report
      input.bytes = Buffer.byteLength(resources.text)
      input.sha256 = hash(resources.text)
    }
    const cancel = { type: 'cancel', reason: 'operator', request: hello.request }
    assert(valid(hello) && valid(call) && valid(cancel))
    const exchange = message => JSON.parse(runInNewContext(
      code + '\n' + bridge + '\n' +
      'const c = connect(...JSON.parse(payload)); JSON.stringify([c.ready, c.receive(...JSON.parse(args)),c.progress])',
      { WebAssembly: undefined, console: undefined, payload: JSON.stringify([manifest, hello]), args: JSON.stringify([message, resources]) },
      { timeout: 1000, microtaskMode: 'afterEvaluate' }))
    const [ready, reply, progress] = exchange(call)
    // The Rust worker reads the raw result and accumulated progress separately,
    // before converting step files into wire metadata.
    frame(reply, action + ' result')
    frame(progress, action + ' progress')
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
    if (action === 'run') reply.output = stepOutput(reply.output)
    assert(valid(reply) && reply.type === 'result', action + ' invalid output')
    const { output } = reply
    if (kind === 'source') assert.deepEqual(output, resources, action + ' revision or tree_sha256 mismatch')
    if (action === 'parse') assert.deepEqual(output.evidence, [call.input.report])
    if (action === 'preview') assert.equal(output.acceptable, true, 'preview rejected')
    if (action === 'prepare') assert.equal(output.prepared, true, 'prepare rejected')
    if (['publish', 'rollback'].includes(action))
      assert.deepEqual(output, receipt, action + ' remote_id must match operation and sha256 must match artifact')
    if (action === 'verify') assert.deepEqual(output, { ...receipt, verified: true }, 'verify receipt mismatch')
    if (action === 'reconcile') assert.deepEqual(output, absent ? { state: 'absent' } : { ...receipt, state: 'accepted' },
      absent ? 'reconcile must confirm absence' : 'reconcile receipt mismatch')
    assert(!valid({ ...reply, unknown: true }))
  }
  for (const action of manifest.actions) {
    exercise(action)
    if (action === 'reconcile') exercise(action, true)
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
