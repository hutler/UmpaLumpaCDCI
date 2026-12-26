// Stage and exercise an actual distribution using ephemeral trust, outside the checkout.
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { copyFileSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, posix, resolve } from 'node:path'
import { parseArgs } from 'node:util'
import { exercise } from './agent-deployment.mjs'

const { values } = parseArgs({options: {
  'bin-dir': { type: 'string', default: 'target/debug' },
  'previous-dir': { type: 'string' }, out: { type: 'string' },
}})
const windows = process.platform === 'win32'
const work = mkdtempSync(join(tmpdir(), 'smelt guide-'))
const key = join(work, 'test.key')
const out = values.out ? resolve(values.out) : join(work, 'archives')
const read = file => readFileSync(file, 'utf8').replaceAll('\r\n', '\n')
const sha = file => createHash('sha256').update(readFileSync(file)).digest('hex')
const node = (...args) => execFileSync(process.execPath, args, { encoding: 'utf8' })
const sign = 'scripts/sign-release.mjs'

function checkLinks(files, docs) {
  for (const [file, text] of docs) {
    for (const [, href] of text.matchAll(/\]\(([^)\s]+)\)/g)) {
      if (/^https?:/.test(href)) continue
      const [path, anchor] = decodeURIComponent(href).split('#')
      const target = path ? posix.join(posix.dirname(file), path).replace(/\/$/, '') : file
      assert(files.has(target), file + ': missing ' + href)
      if (anchor) {
        const headers = [...docs.get(target).matchAll(/^#+ (.+)$/gm)].map(([, h]) =>
          h.toLowerCase().replace(/[^\p{L}\p{N} _-]/gu, '').replaceAll(' ', '-'))
        assert(headers.includes(anchor), file + ': missing anchor ' + href)
      }
    }
  }
}

function inspect(pkg) {
  const files = new Set(readdirSync(pkg, { recursive: true }).map(f => f.replaceAll('\\', '/')))
  const docs = new Map([...files].filter(f => f.endsWith('.md')).map(f => [f, read(join(pkg, f))]))
  const version = JSON.parse(read(join(pkg, 'release.json'))).version.join('\\.')
  assert.ok(docs.get('docs/install.md').includes('Smelter-' + version + '-linux-x64\\.tar\\.gz$'))
  assert.ok(docs.get('docs/user-guide.md').includes('Smelter-' + version + '-windows-x64\\.zip$'))
  assert(!files.has('tests') && !files.has('.git') && !files.has('docs/agents/AGENTS.md'))
  for (const name of ['AGENTS.md', 'README.md', 'docs/install.md', 'docs/agents/deployment.md',
    'docs/agents/projects.md', 'docs/agents/administration.md', 'docs/agents/security.md',
    'docs/agents/networking.md', 'docs/agents/disaster-recovery.md', 'docs/agents/troubleshooting.md',
    'docs/agents/monitoring.md', 'docs/agents/extensions.md']) assert(docs.has(name), name)
  assert(docs.get('README.md').includes('](AGENTS.md)'))
  for (const name of ['examples/mixed.yml', 'examples/smelter.yml', 'examples/lode.yml']) assert(files.has(name), name)
  const start = read(join(pkg, 'START.txt'))
  assert(start.includes('AGENTS.md') && start.includes(windows ? 'PowerShell 7' : 'Bash'))
  assert(!start.includes(windows ? 'Linux x64' : '.exe'))
  checkLinks(files, docs)
  const missing = new Set(files)
  missing.delete('docs/agents/deployment.md')
  assert.throws(() => checkLinks(missing, docs), /missing/)
  for (const href of ['docs/agents/missing.md', 'docs/agents/Security.md', '#missing-anchor']) {
    assert.throws(() => checkLinks(files, new Map(docs).set('AGENTS.md', '[test](' + href + ')')), /missing/)
  }
  node(join(pkg, 'sdk/check.mjs'), '--json')
}

function pack(source, label, guides) {
  const stage = join(work, label)
  mkdirSync(stage)
  for (const stem of ['smelter', 'smelter-agent', 'smelter-game', 'smelter-setup']) {
    const file = stem + (windows ? '.exe' : '')
    copyFileSync(join(source, file), join(stage, file))
  }
  const log = node(sign, 'sign', key, stage)
  const version = JSON.parse(read(join(stage, 'release.json'))).version.join('.')
  if (guides) node('scripts/package-guides.mjs', stage)
  else assert.equal(version, '1.3.0')
  const name = label + (windows ? '.zip' : '.tar.gz')
  const archive = join(out, name)
  execFileSync('tar', [windows ? '-acf' : '-czf', archive, '-C', stage, ...readdirSync(stage)])
  const trust = {
    version, name, archiveSha: sha(archive), setupSha: log.match(/setup SHA-256 (\w+)/)[1],
    key: log.match(/Ed25519 public key (\w+)/)[1],
  }
  console.log('Test package', version, name, trust.archiveSha, 'setup', trust.setupSha,
    'public key fingerprint', createHash('sha256').update(Buffer.from(trust.key, 'hex')).digest('hex'))
  return trust
}

try {
  mkdirSync(out)
  node(sign, 'keygen', key)
  // The installer requires both a later version and a later build timestamp.
  const previous = values['previous-dir'] && pack(resolve(values['previous-dir']), 'previous', false)
  const candidate = pack(resolve(values['bin-dir']), 'candidate', true)
  rmSync(key)
  const archive = join(out, candidate.name)
  const pkg = join(work, 'unpacked')
  mkdirSync(pkg)
  execFileSync('tar', ['-xf', archive, '-C', pkg])
  inspect(pkg)
  await exercise(work, read(join(pkg, 'docs/agents/deployment.md')), { ...candidate, archive })
  writeFileSync(join(out, 'trust.json'), JSON.stringify({candidate, previous}, null, 2))
  console.log('Agent distribution, links, offline SDK, installation and restart passed')
} finally {
  rmSync(work, { recursive: true, force: true, maxRetries: 6 })
}
