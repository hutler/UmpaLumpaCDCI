// Offline, operator-only writer for a dedicated store and a trusted local input.
// No imports from Smelter and no registry/config access.
import assert from 'node:assert/strict'
import { createHash, randomUUID } from 'node:crypto'
import { lstatSync, mkdirSync, readFileSync, readdirSync, realpathSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { isAbsolute, join, relative, sep } from 'node:path'

const [input, dest, ref] = process.argv.slice(2)
const portable = name => /^[a-zA-Z0-9._ -]{1,255}$/.test(name) && !/[. ]$/.test(name) &&
  !/^(?:con|nul|prn|aux|com[0-9]|lpt[0-9]) *(?:\.|$)/i.test(name) && name.toLowerCase() !== '.git'
assert(input && dest && ref && portable(ref) && /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$/.test(ref),
  'usage: node import.mjs INPUT STORE REF')
assert(lstatSync(input).isDirectory(), 'regular input directory required')
mkdirSync(dest, {recursive:true})
assert(lstatSync(dest).isDirectory())
const source = realpathSync(input)
const store = realpathSync(dest)
const outside = path => isAbsolute(path) || path === '..' || path.startsWith('..' + sep)
assert(outside(relative(source,store)) && outside(relative(store,source)), 'store overlaps source')
for (const name of ['objects','indexes','refs']) {
  const sub = join(store, name)
  mkdirSync(sub, {recursive:true})
  assert(lstatSync(sub).isDirectory())
}
const hash = data => createHash('sha256').update(data).digest('hex')
function put(folder, bytes) {
  const id = hash(bytes)
  const file = join(store, folder, id)
  try {
    writeFileSync(file, bytes, {flag:'wx'})
  } catch (error) {
    if (error.code !== 'EEXIST') throw error
    const stat = lstatSync(file)
    assert(stat.isFile() && stat.nlink === 1 && stat.size === bytes.length && hash(readFileSync(file)) === id,
      'existing object is corrupt')
  }
  return id
}

let entries = 0, total = 0
const files = []
function add(dir, prefix, depth) {
  assert(depth <= 32, 'input too deep')
  const seen = new Set()
  for (const name of readdirSync(dir)) {
    assert(++entries <= 1024 && portable(name) && !seen.has(name.toLowerCase()), 'invalid input tree')
    seen.add(name.toLowerCase())
    const file = join(dir, name)
    const stat = lstatSync(file)
    const path = prefix + name
    assert(path.length <= 4096)
    if (stat.isDirectory()) add(file, path + '/', depth + 1)
    else {
      total += stat.size
      assert(stat.isFile() && stat.nlink === 1 && total <= 16 * 1024 * 1024, 'input type or size')
      const data = readFileSync(file)
      assert.equal(data.length, stat.size)
      files.push({path, bytes:data.length, sha256:put('objects', data)})
    }
  }
}
add(source, '', 0)
assert(files.length > 0, 'empty snapshot')
files.sort((a,b) => a.path < b.path ? -1 : a.path > b.path ? 1 : 0)
const tree = createHash('sha256')
for (const {path, bytes, sha256} of files) {
  const record = Buffer.alloc(path.length + 12)
  record.writeUInt32BE(path.length)
  record.write(path, 4)
  record.writeBigUInt64BE(BigInt(bytes), path.length + 4)
  tree.update(record).update(Buffer.from(sha256,'hex'))
}
const index = Buffer.from(JSON.stringify({version:1, files}))
assert(index.length <= 512 * 1024, 'index too large')
const revision = put('indexes', index)
const temp = join(store, 'refs', '.' + randomUUID())
writeFileSync(temp, revision + '\n', {flag:'wx'})
try { renameSync(temp, join(store, 'refs', ref)) }
finally { rmSync(temp, {force:true}) }
console.log(JSON.stringify({revision, tree_sha256:tree.digest('hex')}))
