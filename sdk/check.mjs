// Author-side test host. Only run this on trusted code. Node vm is NOT an isolation boundary.
import assert from 'node:assert/strict'
import { existsSync, readFileSync, mkdtempSync, rmSync } from 'node:fs'
import { isDeepStrictEqual, parseArgs } from 'node:util'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { execFileSync } from 'node:child_process'
import { createHash, randomUUID } from 'node:crypto'
import { runInNewContext } from 'node:vm'
import Ajv from 'ajv/dist/2020.js'

const contract = existsSync(new URL('v1/', import.meta.url)) ? 'v1/' : '../docs/extensions/v1/'
const fixture = file => JSON.parse(readFileSync(new URL(contract + file + '.json', import.meta.url)))
const valid = new Ajv({ strict: true }).compile(fixture('contract.schema'))
const sdk = JSON.parse(readFileSync(new URL('package.json', import.meta.url))).version
const report = { format: 1, engine: 'node-vm', sdk, wire: 1, ok: false, checked: [] }
let position = { phase: 'arguments' }
function cases(path, kind) {
  if (!path) return [undefined]
  const validCases = new Ajv({ strict: true }).compile(JSON.parse(readFileSync(new URL('cases.schema.json', import.meta.url))))
  const data = JSON.parse(readFileSync(path, 'utf8'))
  assert(validCases(data) && data.kind === kind, 'invalid cases file, version or kind')
  return data.cases
}
const hash = data => createHash('sha256').update(data).digest('hex')
const bridge = readFileSync(new URL('bridge.js', import.meta.url), 'utf8')
function portable(value) {
  assert(!value.endsWith('.') && !/^(con|prn|aux|nul|com[0-9]|lpt[0-9])(\.|$)/i.test(value), 'reserved name')
}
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
      portable(name)
      assert(bytes <= 16384, 'step output exceeds 16384 UTF-8 bytes')
    }
    return { name, bytes, sha256: hash(text) }
  })
  return { exit_code, outputs }
}
function verify(dir, path) {
  position = { phase: 'package' }
  const spec = readFileSync(join(dir, 'manifest.json'))
  assert(spec.length <= 65536, 'manifest too large')
  const decode = bytes => new TextDecoder('utf-8', { fatal: true }).decode(bytes)
  const manifest = JSON.parse(decode(spec))
  assert(valid(manifest) && manifest.manifest_version === 1 && manifest.wire.includes(1), 'manifest or version')
  const module = readFileSync(join(dir, 'module.js'))
  assert(module.length && module.length <= 65536 && hash(module) === manifest.identity.sha256, 'module digest')
  const code = decode(module)
  const { kind } = manifest.identity
  position = { phase: 'cases' }
  const inputs = cases(path, kind)
  for (const [index, example] of inputs.entries()) {
    position = { phase: 'input', case: index + 1 }
    exerciseCase(manifest, code, example)
  }
  report.checked.push({ identity: manifest.identity, actions: manifest.actions, cases: inputs.length, cancel: true })
}
function exerciseCase(manifest, code, example) {
  const { kind } = manifest.identity
  const [base, , sample] = fixture(kind).valid
  if (example && kind === 'source') {
    portable(example.source)
    portable(example.ref)
    portable(example.expect.revision)
    if (example.provider === 'snapshot')
      assert(/^[a-f0-9]{64}$/.test(example.expect.revision), 'invalid index digest')
    assert(example.expect.revision.toLowerCase() !== 'refs', 'reserved revision')
    Object.assign(sample.input, { source: example.source }, example.expect)
  }
  if (example && kind === 'delivery') {
    sample.input.target = example.target
    sample.input.artifact.bytes = Buffer.byteLength(example.text)
    sample.input.artifact.sha256 = hash(example.text)
  }
  // A hard-coded receipt copied from the wire example must not pass publish.
  if (kind === 'delivery') sample.input.operation = randomUUID()
  const { artifact, operation } = sample.input
  const receipt = { remote_id: operation, sha256: artifact?.sha256 }
  const { revision, tree_sha256 } = sample.input
  function exercise(action, absent = false) {
    position.phase = 'input'
    position.action = action
    const required = action === 'prepare' ? [action, 'publish'] : [action]
    const hello = { ...base, required }
    const call = structuredClone(sample)
    call.action = action
    let resources = {}
    if (action === 'preview') delete call.input.operation
    if (action === 'prepare') call.input.intent = 'publish'
    if (['verify', 'rollback'].includes(action)) call.input.remote_id = operation
    if (['verify', 'reconcile'].includes(action)) resources = absent ? { remote_id: null, sha256: null } : receipt
    if (action === 'resolve') call.input = { source: sample.input.source, ref: example?.ref ?? 'qa' }
    if (kind === 'source') {
      resources = { revision, tree_sha256 }
      if (action === 'resolve' && example?.provider === 'snapshot') resources = {refs:{[example.ref]:resources}}
    }
    if (action === 'run') {
      call.input.recipe = example?.recipe ?? 'uppercase'
      portable(call.input.recipe)
      resources = { text: example?.text ?? 'Smelter' }
    }
    if (action === 'parse') resources = { text: example?.text ?? '{"passed":2,"failed":1,"skipped":0}' }
    if (action === 'run' || action === 'parse') {
      const input = action === 'run' ? call.input.input : call.input.report
      input.bytes = Buffer.byteLength(resources.text)
      assert(resources.text.isWellFormed() && input.bytes <= 16384 && (action !== 'parse' || input.bytes > 0),
        'invalid text input size or encoding')
      input.sha256 = hash(resources.text)
    }
    const cancel = { type: 'cancel', reason: 'operator', request: hello.request }
    assert(valid(hello) && valid(call) && valid(cancel), 'invalid action input')
    frame(resources, 'resource')
    position.phase = 'execute'
    const exchange = message => JSON.parse(runInNewContext(
      code + '\n' + bridge + '\n' +
      'const channel = connect(...JSON.parse(payload)); JSON.stringify([channel.ready, channel.receive(...JSON.parse(args)),channel.progress])',
      { WebAssembly: undefined, console: undefined, payload: JSON.stringify([manifest, hello]), args: JSON.stringify([message, resources]) },
      { timeout: 1000, microtaskMode: 'afterEvaluate' }))
    const [ready, reply, progress] = exchange(call)
    position.phase = 'response'
    // The Rust worker reads the raw result and accumulated progress separately,
    // before converting step files into wire metadata.
    frame(reply, action + ' result')
    frame(progress, action + ' progress')
    assert(Array.isArray(progress) && progress.length <= 1024, 'invalid progress count')
    let last = 0
    for (const msg of progress) {
      assert(valid(msg) && msg.type === 'progress' && msg.request === hello.request && msg.percent >= last, 'invalid progress')
      last = msg.percent
    }
    assert(valid(ready) && ready.type === 'ready' && ready.request === hello.request)
    assert.deepEqual(ready.identity, manifest.identity)
    assert.deepEqual(ready.supports, manifest.actions)
    position.phase = 'cancel'
    const [cancelReady, cancelled, updates] = exchange(cancel)
    assert.deepEqual(cancelReady, ready)
    assert.deepEqual(updates, [])
    assert.deepEqual(cancelled, { type: 'error', request: hello.request, code: 'cancelled' })
    position.phase = 'response'
    assert.equal(reply.request, hello.request)
    assert.equal(reply.action, action)
    const guestOutput = reply.output
    if (action === 'run') reply.output = stepOutput(reply.output)
    assert(valid(reply) && reply.type === 'result', action + ' invalid output')
    const { output } = reply
    if (kind === 'source') assert.deepEqual(output, {revision, tree_sha256}, action + ' revision or tree_sha256 mismatch')
    if (action === 'parse') assert.deepEqual(output.evidence, [call.input.report])
    if (example && ['run', 'parse'].includes(action)) {
      position.phase = 'expect'
      const expected = action === 'parse' ? { ...example.expect, evidence: [call.input.report] } : example.expect
      assert(isDeepStrictEqual(guestOutput, expected), 'unexpected module output')
    }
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
}
function runExamples() {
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
try {
  const { values, positionals } = parseArgs({allowPositionals:true, options:{ cases:{type:'string'}, json:{type:'boolean'} }})
  assert(positionals.length <= 1 && (values.cases === undefined || (values.cases && positionals[0])),
    'usage: node check.mjs [PACKAGE [--cases FILE]] [--json]')
  if (positionals.length) verify(positionals[0], values.cases)
  else runExamples()
  report.ok = true
  if (values.json) console.log(JSON.stringify(report))
  else for (const { identity, actions } of report.checked)
    console.log(identity.id, identity.version, 'wire 1 OK', actions.join(', '), 'cancel')
} catch (error) {
  const timeout = error?.code === 'ERR_SCRIPT_EXECUTION_TIMEOUT'
  report.error = { ...position, code: timeout ? 'timeout' : 'invalid_' + position.phase }
  if (process.argv.slice(2).includes('--json')) console.log(JSON.stringify(report))
  else {
    const reason = timeout ? 'execution timeout' : ['execute','cancel'].includes(position.phase) ? 'module failed' : error?.message
    console.error(position, reason)
  }
  process.exitCode = 1
}
