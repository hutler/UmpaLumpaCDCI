import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import { chmodSync, copyFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { freePort, until } from './harness.mjs'

const windows = process.platform === 'win32'
const shell = windows ? 'pwsh' : 'bash'

function snippets(text, selected) {
  const blocks = new Map()
  for (const section of text.split(/^## /m).slice(1)) {
    const title = section.split('\n')[0]
    if (selected && !selected.includes(title)) continue
    const pair = Object.fromEntries([...section.matchAll(/^```(powershell|bash)\n([\s\S]*?)^```/gm)].map(m => m.slice(1)))
    assert(pair.bash && pair.powershell, 'missing OS example: ' + title)
    assert(!/\.exe\b|\$LASTEXITCODE|ConvertFrom-Json|Expand-Archive/i.test(pair.bash), 'PowerShell in Bash')
    assert(!/\b(sha256sum|chmod|umask)\b/.test(pair.powershell), 'Bash in PowerShell')
    blocks.set(title, windows ? pair.powershell : pair.bash)
  }
  return blocks
}

// Run only the reviewed deployment examples from this checkout's own archive.
// The harness supplies inputs, credential transfers and terminal lifecycle.
export async function exercise(work, guide, { archive, archiveSha, setupSha, key }) {
  const blocks = snippets(guide)
  assert.throws(() => snippets(guide.replace('```bash\n', '```bash\nwhoami.exe\n')), /PowerShell in Bash/)
  const project = readFileSync(join(work, 'unpacked/docs/agents/projects.md'), 'utf8').replaceAll('\r\n', '\n')
  const register = 'Регистрация demo'
  const start = 'Единственный запуск'
  const verify = 'Проверка результата'
  for (const [name, code] of snippets(project, [register, start, verify])) blocks.set(name, code)
  const port = await freePort()
  const vars = { outDir: work, archive, archiveSha, setupSha, key, dns: 'localhost',
    listen: '127.0.0.1:' + port, url: 'https://localhost:' + port }
  for (const name of ['pkg', 's', 'a', 'p', 'adminClient', 'client']) vars[name] = join(work, name)
  const { s, a, client, adminClient } = vars
  const init = windows ? "$ErrorActionPreference='Stop'\n" : 'set -euo pipefail\numask 077\n'
  const env = { ...process.env }
  let header = init
  for (const [k, v] of Object.entries(vars)) {
    env['TEST_' + k] = v
    header += (windows ? '$' + k + '=$env:TEST_' : k + '=$TEST_') + k + '\n'
  }
  const opts = { cwd: work, env, windowsHide: true }
  let index = 0
  function script(...names) {
    const file = join(work, ++index + (windows ? '.ps1' : '.sh'))
    const body = names.map(name => {
      assert(blocks.has(name), name)
      return blocks.get(name)
    }).join('\n')
    writeFileSync(file, header + body)
    return windows ? ['-NoProfile', '-NonInteractive', '-File', file] : [file]
  }

  const paths = 'Проверка путей'
  const doctor = 'Проверка остановленного сервера'
  execFileSync(shell, script('Пути и проверка пакета', 'Установка ролей', 'Установка издателя',
    paths, 'Первый запуск сервера', doctor), { ...opts, timeout: 120000 })
  function transfer(dir, source, name) {
    const file = join(dir, name)
    copyFileSync(join(source, name), file)
    chmodSync(file, 0o600)
  }
  for (const [dir, role] of [[client, 'operator'], [adminClient, 'admin']]) {
    mkdirSync(dir, { mode: 0o700 })
    transfer(dir, join(s, 'data'), 'cert.pem')
    transfer(dir, join(s, 'data'), role + '.token')
  }
  const ci = execFileSync(join(s, windows ? 'smelter-setup.exe' : 'smelter-setup'), ['path', s], opts).toString().trim()
  const cli = (...args) => JSON.parse(execFileSync(ci, ['--server', vars.url, '--data-dir', adminClient,
    '--role', 'admin', '--json', ...args], { ...opts, timeout: 8000, stdio: 'pipe' }))
  let identity
  for (const restart of [false, true]) {
    const children = []
    function launch(name) {
      const child = spawn(shell, script(paths, name), { ...opts, detached: !windows, stdio: ['ignore', 'ignore', 'inherit'] })
      children.unshift(child)
    }
    try {
      if (restart) {
        const data = join(s, 'data')
        const registry = JSON.parse(project.match(/```json\n([\s\S]*?)```/)[1])
        writeFileSync(join(data, 'projects.json'), JSON.stringify(registry), { flag: 'wx' })
        copyFileSync(join(vars.pkg, 'examples/smelter.yml'), join(data, 'demo.yml'))
        execFileSync(shell, script(paths, register, doctor), opts)
      }
      launch('Запуск сервера')
      await until(() => {
        try { return cli('queue') } catch { return false }
      })
      if (!restart) {
        execFileSync(shell, script(paths, 'Регистрация исполнителя'), opts)
        transfer(join(a, 'data'), adminClient, 'enroll.token')
        transfer(join(a, 'data'), join(s, 'data'), 'cert.pem')
      }
      launch(restart ? 'Повторный запуск' : 'Подключение исполнителя')
      const agent = await until(() => cli('queue').agents.find(item => cli('agent', item.id, 'status').online))
      const state = readFileSync(join(a, 'data/agent.json'), 'utf8')
      if (restart) {
        assert(state === identity, 'agent identity changed')
        assert(cli('agent', agent.id, 'resume').online)
      } else identity = state
      execFileSync(shell, script(paths, 'Проверка задания'), { ...opts, timeout: 135000 })
      if (restart) execFileSync(shell, script(paths, start, verify), { ...opts, timeout: 135000 })
      cli('agent', agent.id, 'drain')
      await until(() => cli('agent', agent.id, 'status').ready_to_stop)
    } finally {
      for (const child of children) {
        if (child.exitCode !== null || child.signalCode !== null) continue
        const stopped = once(child, 'exit')
        if (windows) execFileSync('taskkill', ['/PID', String(child.pid), '/T', '/F'], opts)
        else process.kill(-child.pid, 'SIGTERM')
        await stopped
      }
    }
  }
}
