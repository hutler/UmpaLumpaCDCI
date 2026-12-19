// Author work happens outside the checkout with only an absolute Node executable.
import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import { existsSync, readFileSync, writeFileSync } from 'node:fs'
import { request } from 'node:https'
import { join, resolve } from 'node:path'
import { setup, until } from './harness.mjs'

const h = await setup()
const { serverDir, agentDir, serverUrl, dir, cli } = h
const write = (file, value) => writeFileSync(file, JSON.stringify(value))
const node = (ok, ...args) => {
  const result = spawnSync(process.execPath, args, { cwd: dir, windowsHide: true, timeout: 15000,
    env: { ...process.env, Path:'', PATH:'', NODE_PATH:'', NODE_OPTIONS:'' }, encoding:'utf8' })
  assert.ifError(result.error)
  assert.equal(result.status, ok ? 0 : 1, result.stderr + result.stdout)
  return JSON.parse(result.stdout)
}
function check(kind, cases, error) {
  write(join(dir, 'inputs.json'), { version:1, kind, cases })
  const result = node(!error, 'kit/check.mjs', kind, '--json', '--cases', 'inputs.json')
  assert.equal(result.engine, 'node-vm')
  assert.equal(result.format, 1)
  assert.equal(result.ok, !error)
  if (error) assert.equal(result.error.code, error, JSON.stringify(result))
  else {
    assert.equal(result.checked[0].cancel, true)
    assert.equal(result.checked[0].cases, cases.length)
  }
  return result
}
function pack(kind, js) {
  writeFileSync(join(dir, kind + '.js'), js)
  return node(true, 'kit/package.mjs', kind, 'lab.' + kind, '1.0.0', kind + '.js', kind)
}
function install(data, pkg) {
  execFileSync(h.bin('smelter'), ['--data-dir', data, 'extension', 'install', '--manifest', pkg.manifest,
    '--module', pkg.module, '--sha256', pkg.sha256, '--confirm'], { cwd: dir, windowsHide:true, stdio:'pipe' })
}
function api(path, status = 200, method = 'GET') {
  const token = readFileSync(join(serverDir, 'admin.token'), 'utf8').trim()
  return new Promise((resolve, reject) => {
    const req = request(serverUrl + '/api/v1/' + path, { ca: readFileSync(join(serverDir, 'cert.pem')), method,
      headers: { authorization:'Bearer ' + token, 'content-type':'application/json' } }, res => {
      let text = ''
      res.setEncoding('utf8')
      res.on('data', chunk => text += chunk)
      res.on('end', () => {
        try {
          assert.equal(res.statusCode, status, text)
          resolve(status === 200 ? JSON.parse(text) : text)
        } catch (e) { reject(e) }
      })
    })
    req.on('error', reject).end(method === 'POST' ? '{}' : undefined)
  })
}
const input = { recipe:'count', text:'тест,два', expect:{ exit_code:0, files:{ counts:'2|0|1' } } }
const report = { text:'2|0|1', expect:{ passed:2, failed:0, skipped:1 } }
function plan(recipe, status) {
  write(join(serverDir, 'demo.yml'), { version:1, jobs:{
    build:{ command:[process.execPath, '-e', "require('fs').writeFileSync('input'," + JSON.stringify(input.text) + ")"],
      artifacts:['input'] },
    convert:{ needs:['build'], inputs:[{ from:'build', path:'input' }], step:{ extension:'lab.step', recipe },
      artifacts:['counts'], report:{ extension:'lab.report', artifact:'counts' },
      timeout_secs:recipe === 'stall' && status === 'failed' ? 1 : 30 }
  } })
}
async function execute(recipe, status) {
  plan(recipe, status)
  const p = await api('projects/demo/start', 200, 'POST')
  const id = p.runs.find(run => run.name === 'convert').run_id
  if (status === 'cancelled') {
    await until(() => cli('status', id).status === 'running' && cli('logs', id).text.includes('step started'))
    cli('cancel', id)
  }
  const done = await until(() => {
    const run = cli('status', id)
    return ['succeeded','failed','lost','cancelled'].includes(run.status) && run
  })
  assert.equal(done.status, status, JSON.stringify(done))
  if (status !== 'succeeded') assert.deepEqual(cli('artifacts', id), [])
  if (recipe === 'stall' && status === 'failed') assert.match(done.reason, /timeout|timed out/)
  return { id, url:'runs/' + id + '/extension-report?attempt_id=' + done.attempt_id }
}
try {
  const exportResult = node(true, resolve('sdk/bundle.mjs'), 'release')
  writeFileSync(join(dir,'release','.npmrc'), 'private')
  node(true, 'release/bundle.mjs', 'kit')
  assert(!existsSync(join(dir,'kit','.npmrc')))
  assert(existsSync(join(dir,'kit','node_modules','ajv','LICENSE')))
  const smoke = node(true, 'kit/check.mjs', '--json')
  assert.equal(smoke.sdk, exportResult.sdk)
  assert.equal(smoke.checked.length, 4)
  for (const [kind, example] of [
    ['source', {source:'game', ref:'main', expect:{revision:'v2', tree_sha256:'1'.repeat(64)}}],
    ['delivery', {target:'review', text:'новая сборка'}]
  ]) {
    node(true, 'kit/package.mjs', kind, 'lab.'+kind, '1.0.0', 'kit/examples/'+kind+'.js', kind)
    check(kind, [example])
  }
  const step = pack('step', `const extension={run(input,{text},progress){
    progress(25,"reading")
    if(input.recipe==="stall")for(;;){}
    if(input.recipe==="backwards")progress(20,"writing")
    const counts=input.recipe==="badreport"?"bad":text.split(",").length+"|0|1"
    const result={exit_code:0,files:{counts}}
    if(input.recipe==="extra")result.extra=true
    return result
  }}`)
  const parser = pack('report', `const extension={parse(input,{text}){
    const [passed,failed,skipped]=text.split("|").map(Number)
    if(text==="bad")return {passed:2,failed:0,skipped:1,evidence:[]}
    return {passed,failed,skipped,evidence:[input.report]}
  }}`)
  check('step', [input, {recipe:'count',text:'a',expect:{exit_code:0,files:{counts:'1|0|1'}}}])
  check('report', [report])
  check('step', [input, {...input, extra:true}], 'invalid_cases')
  assert.equal(check('step', [input, {...input, text:'a'}], 'invalid_expect').error.case, 2)
  check('report', [{...report, text:'bad'}], 'invalid_response')
  const manifest = JSON.parse(readFileSync(step.manifest))
  for (const bad of [{wire:[2]}, {extra:true}]) {
    write(step.manifest, {...manifest, ...bad})
    check('step', [input], 'invalid_package')
    assert.throws(() => install(serverDir, step))
  }
  write(step.manifest, manifest)
  install(serverDir, step)
  install(agentDir, step)
  install(serverDir, parser)
  for (const id of ['lab.step','lab.report']) cli('extension','check',id)
  write(join(serverDir, 'projects.json'), {projects:[{name:'demo',file:'demo.yml'}]})
  plan('count')
  await h.startServer()
  h.startAgent()
  const { id, url } = await execute('count', 'succeeded')
  const output = join(dir, 'counts')
  cli('download', id, 'counts', '--out', output)
  assert.equal(readFileSync(output,'utf8'), report.text)
  const { evidence, ...counts } = (await api(url)).result
  assert.deepEqual(counts, report.expect)
  assert.equal(evidence[0].run_id, id)
  await api((await execute('badreport', 'succeeded')).url, 422)
  for (const recipe of ['extra','backwards','stall']) {
    check('step', [{...input, recipe}], recipe === 'stall' ? 'timeout' : 'invalid_response')
    await execute(recipe, 'failed')
  }
  await execute('stall', 'cancelled')
  console.log('Offline SDK + QuickJS OK: custom step, report, data and expectations, progress, timeout, cancellation')
} finally { await h.cleanup() }
