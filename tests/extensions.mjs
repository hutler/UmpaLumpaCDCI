// Test the installed Rust host, the example author SDK and the binary transport separately.
import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { setup } from './harness.mjs'
import { wrongRevision, forgedReceipts, textLimit, textOver, frameOver } from './sdk-vectors.mjs'

const h = await setup()
const { serverDir, dir, bin } = h
const exe = bin('smelter')
const root = join(dir, 'worker-temp')
mkdirSync(root)
const secret = 'never-export-this-test-token'
const env = { ...process.env, TEMP:root, TMP:root, TMPDIR:root, SMELTER_TEST_SECRET:secret }
const run = (args, input) => spawnSync(exe, args, { cwd:dir, input, env, windowsHide:true, timeout:12000 })
function cli(ok, ...args) {
  const r = run(['--data-dir', serverDir, 'extension', ...args])
  assert.ifError(r.error)
  assert.equal(r.status, ok ? 0 : 1, r.stderr.toString())
  assert(!(r.stderr + r.stdout).includes(secret))
  assert.deepEqual(readdirSync(root), [], 'worker directory leaked')
  return ok ? JSON.parse(r.stdout) : r.stderr.toString()
}
const pack = (version, file) => JSON.parse(execFileSync(process.execPath, [
  'sdk/package.mjs', 'step', 'example.step', version, file, join(dir, version)]))
const args = p => ['--manifest', p.manifest, '--module', p.module, '--sha256', p.sha256]
function frame(value) {
  const b = Buffer.from(JSON.stringify(value))
  const header = Buffer.alloc(4)
  header.writeUInt32BE(b.length)
  return Buffer.concat([header, b])
}
function frames(bytes) {
  const out = []
  while (bytes.length) {
    const n = bytes.readUInt32BE()
    assert(n > 0 && n <= 65536 && n + 4 <= bytes.length)
    out.push(JSON.parse(bytes.subarray(4,n + 4)))
    bytes = bytes.subarray(n + 4)
  }
  return out
}
function checkStandaloneSdk() {
  // Extract the author kit and already installed dependencies outside the checkout.
  const out = join(dir, 'unpacked')
  mkdirSync(out)
  const archive = join(dir, 'sdk.tar')
  execFileSync('tar', ['-cf', archive, 'sdk', 'docs/extensions/v1'])
  execFileSync('tar', ['-xf', archive, '-C', out])
  const options = { cwd: out, encoding: 'utf8', windowsHide: true, timeout: 15000 }
  execFileSync(process.execPath, ['sdk/check.mjs'], options)
  const vectors = [
    ['source', wrongRevision, /resolve revision or tree_sha256 mismatch/],
    ...forgedReceipts.map(code => ['delivery', code, /publish remote_id must match operation/]),
    ['delivery', 'extension.publish = i => ({remote_id:"00000000-0000-4000-8000-000000000004",sha256:i.artifact.sha256})',
      /publish remote_id must match operation/],
    ['delivery', 'extension.verify = (_,r) => ({...r,verified:false})', /verify receipt mismatch/],
    ['delivery', 'extension.reconcile = () => ({state:"absent"})', /reconcile receipt mismatch/],
    ['delivery', 'extension.reconcile = (i,r) => r.remote_id ? ({...r,state:"accepted"}) : ({state:"unknown"})',
      /reconcile must confirm absence/],
    ['step', textLimit],
    ['step', textOver, /step output exceeds 16384 UTF-8 bytes/],
    ['step', frameOver, /result exceeds the 65536-byte frame limit/],
    ['step', textLimit.replace('result:', 'custom_output:')],
  ]
  for (const [index, [kind, code, error]] of vectors.entries()) {
    const example = readFileSync(join(out, 'sdk/examples/' + kind + '.js'), 'utf8')
    writeFileSync(join(out, 'case.js'), kind === 'step' ? code : example + '\n' + code)
    const dest = 'case-' + index
    execFileSync(process.execPath, ['sdk/package.mjs', kind, 'case.' + kind, '1.0.0', 'case.js', dest], options)
    const result = spawnSync(process.execPath, ['sdk/check.mjs', dest], options)
    assert.ifError(result.error)
    assert.equal(result.status, error ? 1 : 0, result.stderr)
    if (error) assert.match(result.stderr, error)
    else assert.match(result.stdout, /wire 1 OK/)
  }
}
try {
  checkStandaloneSdk()
  assert.deepEqual(cli(true, 'list'), [])
  const js = join(dir, 'probe.js')
  const original = readFileSync('sdk/examples/step.js', 'utf8')
  writeFileSync(js, `for(const key of ['process','require','module','fetch','XMLHttpRequest','WebSocket',
    'Worker','std','os','Deno','Bun','readFile','load','print','WebAssembly']) {
    if(typeof globalThis[key]!=='undefined') throw Error('ambient binding')
  }
  ` + original)
  const p = pack('1.0.0', js)
  execFileSync(process.execPath, ['sdk/check.mjs', join(dir, '1.0.0')])
  const spec = JSON.parse(readFileSync(p.manifest))
  const id = spec.identity.id
  cli(false, 'install', ...args(p))
  cli(false, 'install', ...args({ ...p, sha256:'0'.repeat(64) }), '--confirm')
  for (const change of [{wire:[2]}, {wire:[1,1]}, {extra:true}, {permissions:['workspace.read']},
    {actions:['run','publish']}, {permissions:[...spec.permissions,'receiver.write']},
    {identity:{ ...spec.identity, version:'0.01.3' }}]) {
    writeFileSync(p.manifest, JSON.stringify({ ...spec, ...change }))
    cli(false, 'install', ...args(p), '--confirm')
  }
  assert(!existsSync(join(serverDir, 'extensions.json')))
  writeFileSync(p.manifest, JSON.stringify(spec))
  const a = cli(true, 'install', ...args(p), '--confirm')
  assert.deepEqual(a.identity, spec.identity)
  cli(false, 'install', ...args(p), '--confirm')
  cli(false, 'update', ...args(p), '--confirm')
  const v2 = pack('1.1.0', 'sdk/examples/step.js')
  const second = cli(true, 'update', ...args(v2), '--confirm').identity
  assert.deepEqual(cli(true, 'list')[0].previous, [a.identity])
  const v3 = pack('1.2.0', 'sdk/examples/step.js')
  const third = cli(true, 'update', ...args(v3), '--confirm').identity
  assert.deepEqual(cli(true, 'rollback', id, '--confirm').identity, second)
  cli(true, 'disable', id, '--confirm')
  cli(true, 'disable', id, '--confirm')
  cli(false, 'check', id)
  assert.equal(cli(true, 'rollback', id, '--confirm').enabled, false)
  const path = join(serverDir,'extensions.json')
  const floor = () => {
    const snapshot = readFileSync(path)
    assert.match(cli(false, 'rollback', id, '--confirm'), /no previous extension version/)
    assert.deepEqual(readFileSync(path), snapshot)
  }
  floor()
  assert.deepEqual(cli(true, 'list')[0].archived, [third, second])
  const next = pack('1.3.0', 'sdk/examples/step.js')
  assert.equal(cli(true, 'update', ...args(next), '--confirm').enabled, false)
  assert.deepEqual(cli(true, 'rollback', id, '--confirm').identity, a.identity)
  floor()
  // 1.1.0 mixed withdrawn and earlier versions in one array. Never infer their order.
  const old = JSON.parse(readFileSync(path))
  delete old[id].rollback
  writeFileSync(path, JSON.stringify(old))
  floor()
  const before = readFileSync(path)
  cli(false, 'update', ...args({...v2, module:p.module, sha256:p.sha256}), '--confirm')
  const altered = JSON.parse(readFileSync(v2.manifest))
  altered.identity.sha256 = p.sha256
  const other = join(dir,'altered.json')
  writeFileSync(other, JSON.stringify(altered))
  assert.match(cli(false, 'update', ...args({...p, manifest:other}), '--confirm'), /archived extension package mismatch/)
  assert.deepEqual(readFileSync(path), before)
  const restored = cli(true, 'update', ...args(v2), '--confirm')
  assert.equal(restored.enabled, false)
  assert.deepEqual(restored.identity, second)
  assert.deepEqual(restored.previous, [a.identity])
  cli(true, 'enable', id, '--confirm')
  assert.deepEqual(cli(true, 'enable', id, '--confirm').identity, second)
  assert.deepEqual(cli(true, 'rollback', id, '--confirm').identity, a.identity)
  floor()
  const bytes = readFileSync(path)
  const tampered = JSON.parse(bytes)
  tampered[id].current.module += ' '
  writeFileSync(path,JSON.stringify(tampered))
  cli(false,'check',id)
  writeFileSync(path,bytes)
  for (const [i, source] of [
    'throw Error("' + secret + '")', 'const extension = {}',
    'const extension = {run(){}}; JSON.stringify=()=> "x".repeat(65537)',
    'const extension = {run(){}}; JSON.stringify=()=> "{"',
    'const extension = {run(){}}; const x="X".repeat(30000000)',
    'while(true){}'
  ].entries()) {
    writeFileSync(js, source)
    const bad = pack('2.0.'+i,js)
    cli(false,'update',...args(bad),'--confirm')
    assert.deepEqual(readFileSync(path),bytes)
  }
  const [hello,,call] = JSON.parse(readFileSync('docs/extensions/v1/step.json')).valid
  call.input.recipe = 'uppercase'
  const bootstrap = { manifest:spec, module:readFileSync(p.module,'utf8') }
  const request = Buffer.concat([bootstrap, hello, call, {text:'test'}].map(frame))
  const samples = []
  const worker = input => run(['--smelter-extension-worker'],input)
  for (let i=0; i<12; ++i) {
    const start = performance.now()
    const result = worker(request)
    samples.push(performance.now()-start)
    assert.equal(result.status,0)
    const [ready,progress,reply,files] = frames(result.stdout)
    assert.deepEqual(ready.identity,spec.identity)
    assert.equal(progress.stage,'reading')
    assert.equal(reply.action,'run')
    assert.deepEqual(files,{result:'TEST'})
  }
  for (const broken of [Buffer.alloc(4), Buffer.from([0,1,0,1]), frame('invalid'),
    Buffer.from([0,0,0,1,0xff]), request.subarray(0,-2)]) {
    const failure = worker(broken)
    assert.ifError(failure.error)
    assert.equal(failure.status,1)
  }
  if (process.platform === 'win32') {
    for(let i=0;i<32;++i) assert.equal(run(['--help']).status,0)
  }
  samples.sort((a,b)=>a-b)
  console.log('M7 registry, cancellation, isolation and wire OK. Median worker round trip (12 runs):',
    ((samples[5]+samples[6])/2).toFixed(1), 'ms')
} finally { await h.cleanup() }
