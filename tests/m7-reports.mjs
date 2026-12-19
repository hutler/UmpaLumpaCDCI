import { createRequire } from 'node:module'
// Real HTTPS server and agent. Report extensions only run on the server.
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { readFileSync, writeFileSync } from 'node:fs'
import { request } from 'node:https'
import { join } from 'node:path'
import { setup, until } from './harness.mjs'

const h = await setup()
const { serverDir, serverUrl, dir, cli } = h
const save = (path, data) => writeFileSync(join(serverDir, path), JSON.stringify(data))
const ca = readFileSync(join(serverDir, 'cert.pem'))
function api(path, status = 200, role = 'reader', method = 'GET') {
  return new Promise((resolve, reject) => {
    const token = role ? readFileSync(join(serverDir, role + '.token'), 'utf8').trim() : 'invalid'
    const req = request(serverUrl + '/api/v1/' + path, { ca, method, agent: false,
      headers: { authorization: 'Bearer ' + token, 'content-type': 'application/json' } }, res => {
      let text = ''
      res.setEncoding('utf8')
      res.on('data', s => text += s)
      res.on('end', () => {
        try {
          assert.equal(res.statusCode, status, path + ' ' + text)
          resolve(status === 200 ? JSON.parse(text) : text)
        } catch (e) { reject(e) }
      })
    })
    req.on('error', reject).end(method === 'POST' ? '{}' : undefined)
  })
}
function install(version, source, op = 'install') {
  const pkg = JSON.parse(execFileSync(process.execPath, ['sdk/package.mjs', 'report', 'example.report',
    version, source, join(dir, version)]))
  return cli('extension', op, '--manifest', pkg.manifest, '--module', pkg.module, '--sha256', pkg.sha256, '--confirm')
}
const counts = { passed: 5, failed: 2, skipped: 1 }
function project(code) {
  save('demo.yml', { version: 1, jobs: { demo: {
    command: [process.execPath, '-e', "require('fs').writeFileSync('report.txt'," + code + ')'],
    artifacts: ['report.txt'], report: { extension: 'example.report', artifact: 'report.txt' }
  } } })
}
async function run(path = 'projects/demo/start') {
  const p = await api(path, 200, 'admin', 'POST')
  const id = p.runs[0].run_id
  const attempt = await until(async () => {
    const item = await api('runs/' + id)
    if (['queued', 'running'].includes(item.status)) return false
    assert.equal(item.status, 'succeeded', JSON.stringify(item))
    return item.attempt_id
  })
  return { id, attempt, pipeline: p.pipeline_id, url: 'runs/' + id + '/extension-report?attempt_id=' + attempt }
}
try {
  const pin = install('1.0.0', 'sdk/examples/report.js').identity
  save('projects.json', { projects: [{ name: 'demo', file: 'demo.yml' }] })
  project(JSON.stringify(JSON.stringify(counts)))
  await h.startServer()
  h.startAgent()
  const a = await run()
  if (process.env.SMELTER_REPORT_BROWSER) await checkBrowser(a, pin)
  const report = await api(a.url)
  assert.deepEqual(report.identity, pin)
  const [file] = await api('runs/' + a.id + '/artifacts')
  assert.deepEqual(report.result, { ...counts, evidence: [
    { run_id: a.id, attempt_id: a.attempt, bytes: file.size, sha256: file.sha256 }
  ] })
  await api(a.url, 401, null)
  const evil = join(dir, 'foreign.js')
  writeFileSync(evil, readFileSync('sdk/examples/report.js', 'utf8')
    .replace('[input.report]', "[{...input.report,attempt_id:'00000000-0000-4000-8000-000000000000'}]"))
  install('1.1.0', evil, 'update')
  const b = await run('pipelines/' + a.pipeline + '/retry')
  assert.deepEqual((await api(b.url)).identity, pin)
  await api(a.url.replace(a.attempt, b.attempt), 409)
  const c = await run()
  assert.match(await api(c.url, 422), /evidence/)
  cli('extension', 'disable', pin.id, '--confirm')
  await api(a.url, 409)
  cli('extension', 'rollback', pin.id, '--confirm')
  cli('extension', 'enable', pin.id, '--confirm')
  project("'a'.repeat(16385)")
  await api((await run()).url, 413)
  project("'invalid-json'")
  await api((await run()).url, 422)
  project(JSON.stringify(JSON.stringify({ ...counts, failed: -1 })))
  await api((await run()).url, 422)
  const blob = join(serverDir, 'artifacts', file.sha256)
  writeFileSync(blob, Buffer.alloc(file.size))
  assert.match(await api(a.url, 422), /integrity/)
  writeFileSync(blob, Buffer.alloc(1))
  await api(a.url, 422)
  console.log('M7 reports OK: reader, replay, disabled parser, counts, evidence, attempt, size and digest')
} finally { await h.cleanup() }

async function checkBrowser(a, pin) {
  const { chromium } = createRequire(import.meta.url)('playwright-core')
  const browser = await chromium.launch({executablePath:process.env.SMELTER_CHROME,headless:true})
  try {
    for (const width of [1440,390]) {
      const page=await browser.newPage({ignoreHTTPSErrors:true,viewport:{width,height:900}})
      page.setDefaultTimeout(10000)
      const errors=[]
      page.on('pageerror',err=>errors.push(err.message))
      await page.goto(serverUrl+'/runs/'+a.id)
      await page.locator('#token').fill(readFileSync(join(serverDir,'reader.token'),'utf8').trim())
      await page.locator('#token').press('Enter')
      const area=page.getByRole('region',{name:'Extension test report'})
      await area.getByText('5 passed · 2 failed · 1 skipped').waitFor()
      await area.locator('summary').click()
      await area.getByText('Parser SHA-256 '+pin.sha256).waitFor()
      const sizes=await area.evaluate(el=>[el.clientWidth,el.scrollWidth])
      assert.equal(sizes[0],sizes[1], 'report overflows viewport ' + width)
      assert.deepEqual(errors,[])
      await page.close()
    }
  } finally {await browser.close()}
}
