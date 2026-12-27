// Populate an otherwise staged release. No access to the release signing key.
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { execFileSync } from 'node:child_process'
import { constants, copyFileSync, lstatSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { dirname, join, posix, resolve } from 'node:path'

const root = resolve(import.meta.dirname, '..')
assert(process.argv.length === 3, 'usage: node scripts/package-guides.mjs STAGING_DIRECTORY')
const out = resolve(process.argv[2])
const release = JSON.parse(readFileSync(join(out, 'release.json')))
const version = release.version.join('.')
assert.equal(version, readFileSync(join(root, 'Cargo.toml'), 'utf8').match(/^version = "([^"]+)"/m)[1])
assert(['windows-x86_64', 'linux-x86_64'].includes(release.platform))
const windows = release.platform === 'windows-x86_64'
const files = execFileSync('git', ['ls-files', '-z'], { cwd: root, encoding: 'utf8' }).split('\0').filter(Boolean)
const template = 'docs/agents/AGENTS.md'
const destination = file => file === template ? 'AGENTS.md' : file
const bundled = file => /^(README\.md$|LICENSE$|docs\/|examples\/|scripts\/(sign-release|psina-host|psina-link)\.mjs$|sdk\/)/.test(file)
  || (release.format===2 && /^scripts\/m10-[a-z-]+\.mjs$/.test(file))
const contains = path => file => file === path || file.startsWith(path + '/')
const write = (name, text) => writeFileSync(join(out, name), text, { flag: 'wx' })

function link(source, match, title, href) {
  if (/^[a-z]+:/i.test(href)) return match
  const [path, anchor] = href.split('#')
  const target = path ? posix.join(posix.dirname(source), decodeURIComponent(path)).replace(/\/$/, '') : source
  const fragment = anchor ? '#' + anchor : ''
  assert(files.some(contains(target)), source + ': missing ' + href)
  if (bundled(target)) {
    const rel = posix.relative(posix.dirname(destination(source)), destination(target))
    return '[' + title + '](' + (path ? rel : '') + fragment + ')'
  }
  const action = files.includes(target) ? 'blob' : 'tree'
  const url = 'https://github.com/hutler/UmpaLumpaCDCI/' + action + '/v' + version + '/'
  return '[' + title + ' · GitHub](' + url + target + fragment + ')'
}

for (const name of files.filter(f => bundled(f) && !f.startsWith('sdk/'))) {
  const dst = join(out, destination(name))
  const src = join(root, name)
  assert(lstatSync(src).isFile(), name)
  if (release.format===2 && /^scripts\/(m10-|psina-)/.test(name)) {
    assert(lstatSync(dst).isFile(),name)
    for (const file of [src,dst]) assert.equal(createHash('sha256').update(readFileSync(file)).digest('hex'),release.files[name],name)
    continue
  }
  mkdirSync(dirname(dst), { recursive: true })
  if (!name.endsWith('.md')) copyFileSync(src, dst, constants.COPYFILE_EXCL)
  else write(destination(name), readFileSync(src, 'utf8').replace(/\[([^\]\n]*)\]\(([^)\s]+)\)/g, link.bind(null, name)))
}
execFileSync(process.execPath, [join(root, 'sdk/bundle.mjs'), join(out, 'sdk')])

write('START.txt', `Smelter ${version} • ${windows ? 'Windows x64 • PowerShell 7' : 'Linux x64 • Bash • glibc 2.39+'}
Проверьте SHA-256 архива и ${windows ? 'smelter-setup.exe' : 'smelter-setup'} по доверенным данным выпуска.
Установщик проверяет четыре программы. Сохраните release.json и release.sig.
Не исполняйте файлы при несовпадении версии, хеша или открытого ключа Ed25519.

Для ИИ-агента откройте AGENTS.md в этом каталоге.
Для самостоятельной установки откройте docs/install.md.
Первый запуск и повтор без init описаны в docs/agents/deployment.md.
Пример сборки с Git и Lode есть в docs/agents/projects.md.
Оглавление проекта находится в README.md. Ссылки с пометкой GitHub требуют сети.
Руководство пользователя находится в docs/user-guide.md.
Диагностика, роли и MCP описаны в docs/diagnostics.md и docs/automation.md.

${release.format===2
  ? 'Для PSina используйте только подписанные скрипты активного слота. Перенос связанных 1.4.x описан в docs/agents/disaster-recovery.md.'
  : 'Для пилота PSina сначала прочтите docs/integrations/psina.md. После link остановите исполнителей. Не обновляйте связанную 1.4.0 на месте даже в standalone. Используйте копию до привязки в новом каталоге.'}
Перед обновлением остановите роли и сохраните данные по docs/agents/administration.md.
Для восстановления используйте docs/agents/disaster-recovery.md.
Перед первым планом с расширениями сохраните копию для возврата к 1.0.6.
При переходе с 1.1.0 отдельно сохраните исходный extensions.json каждого узла.
До включения snapshot и build_receiver нужна копия для возврата к 1.1.1.
См. docs/extensions/compatibility.md и docs/extensions/README.md.
Модули M8 и SDK экспериментальны. Проверка автономного SDK — node sdk/check.mjs.
Не разрешайте доставку без отдельного согласия владельца.
`)
