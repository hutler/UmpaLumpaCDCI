// Offline export from a checkout or release with npm ci already run.
import assert from 'node:assert/strict'
import { copyFileSync, cpSync, existsSync, lstatSync, mkdirSync, readFileSync } from 'node:fs'
import { basename, join, relative, resolve } from 'node:path'

const sdk = import.meta.dirname
const standalone = existsSync(join(sdk, 'v1'))
const contract = join(sdk, standalone ? 'v1' : '../docs/extensions/v1')
const lock = JSON.parse(readFileSync(join(sdk, 'package-lock.json')))
assert(process.argv.length === 3, 'usage: node bundle.mjs NEW_DIRECTORY')
const out = resolve(process.argv[2])
// Never include untracked author files, npm credentials or a nested checkout.
mkdirSync(out)
for (const name of ['bridge.js', 'bundle.mjs', 'check.mjs', 'package.mjs', 'package.json', 'package-lock.json',
  'types.d.ts', 'README.md', 'cases.schema.json']) copyFileSync(join(sdk, name), join(out, name))
copyFileSync(join(sdk, standalone ? 'LICENSE' : '../LICENSE'), join(out, 'LICENSE'))
mkdirSync(join(out, 'examples'))
mkdirSync(join(out, 'snapshot'))
for (const name of ['source.js', 'import.mjs', 'README.md'])
  copyFileSync(join(sdk, 'snapshot', name), join(out, 'snapshot', name))
mkdirSync(join(out, 'v1'))
for (const name of ['step', 'report', 'source', 'delivery']) {
  copyFileSync(join(sdk, 'examples', name + '.js'), join(out, 'examples', name + '.js'))
}
for (const name of ['contract.schema', 'step', 'report', 'source', 'delivery'])
  copyFileSync(join(contract, name + '.json'), join(out, 'v1', name + '.json'))
for (const [dir, pkg] of Object.entries(lock.packages)) {
  if (!dir) continue
  assert(/^node_modules\/[a-z0-9-]+$/.test(dir), 'unexpected SDK dependency layout')
  const src = join(sdk, dir)
  const actual = JSON.parse(readFileSync(join(src, 'package.json')))
  assert.equal(actual.name, basename(src))
  assert.equal(actual.version, pkg.version, 'run npm ci --ignore-scripts in sdk')
  cpSync(src, join(out, dir), {recursive: true, filter(file) {
    if (basename(file).startsWith('.')) return false
    const stat = lstatSync(file)
    assert(stat.isFile() || stat.isDirectory(), 'expected regular dependency files')
    // Keep the installed runtime and license texts. Omit development configs,
    // test trees, source maps and generated documentation.
    const path = relative(src, file).replaceAll('\\', '/')
    return !path || /^(license|package\.json|index\.js)$/i.test(path) ||
      (/^(dist|lib|es6)(\/|$)/.test(path) && (stat.isDirectory() || /\.(js|json)$/.test(path)))
  }})
}
console.log(JSON.stringify({ sdk: lock.version, wire: 1, directory: out }))
