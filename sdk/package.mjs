import { readFileSync, mkdirSync, writeFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { createHash } from 'node:crypto'

const [kind, id, version, path, dest] = process.argv.slice(2)
const kinds = {
  delivery: [['preview', 'prepare', 'publish', 'verify', 'reconcile'], ['package.read', 'receipt.read', 'receiver.write']],
  source: [['resolve', 'sync'], ['source.read', 'workspace.write']],
  step: [['run'], ['workspace.read', 'output.write']],
  report: [['parse'], ['report.read']],
}
if (!dest || !Object.hasOwn(kinds, kind) || !/^[a-z][a-z0-9_-]*(\.[a-z][a-z0-9_-]*)+$/.test(id) ||
    !/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(version) || id.length > 96 || version.length > 32)
  throw Error('usage: node package.mjs KIND ID X.Y.Z module.js OUTPUT_DIR')
const bytes = readFileSync(path)
if (!bytes.length || bytes.length > 65536) throw Error('module size must be 1..65536 bytes')
new TextDecoder('utf-8', { fatal: true }).decode(bytes)
const sha256 = createHash('sha256').update(bytes).digest('hex')
const [actions, permissions] = kinds[kind]
const spec = { manifest_version: 1, identity: { id, version, sha256, kind }, wire: [1], actions, permissions }
mkdirSync(dest, { recursive: true })
const manifest = resolve(dest, 'manifest.json')
const module = resolve(dest, 'module.js')
writeFileSync(module, bytes, { flag: 'wx' })
writeFileSync(manifest, JSON.stringify(spec, null, 2) + '\n', { flag: 'wx' })
console.log(JSON.stringify({ manifest, module, sha256 }))
