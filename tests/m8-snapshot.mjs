// Independent store, SDK, real resolver, agent capability and frozen retries.
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { request } from 'node:https'
import { join, resolve } from 'node:path'
import { setup, until } from './harness.mjs'
import { setupLode } from './lode.mjs'

const h = await setup()
const { serverDir, agentDir, serverUrl, dir, cli } = h
const run = (bin, ...args) => execFileSync(bin, args, {cwd:dir, windowsHide:true, timeout:30000,
  encoding:'utf8', stdio:'pipe'})
const node = (...args) => JSON.parse(run(process.execPath, ...args))
const store = join(dir,'external store')
const input = join(dir,'input')
const next = join(dir,'agent-next')
const save = (path, data) => writeFileSync(path, JSON.stringify(data))
const project = plan => save(join(serverDir,'game.yml'), plan)
const source = { kind:'extension', extension:'lab.snapshot', url:'demo', provider:'snapshot', path:'assets' }
function publish(value) {
  writeFileSync(join(input,'sub','marker'), value)
  return node('kit/snapshot/import.mjs', input, store, 'main')
}
function install(data, pkg) {
  run(h.bin('smelter'), '--data-dir', data, 'extension', 'install', '--manifest', pkg.manifest,
    '--module', pkg.module, '--sha256', pkg.sha256, '--confirm')
}
function allow(data, pkg, changes = {}) {
  const role = data === serverDir ? 'server' : 'agent'
  const { identity } = JSON.parse(readFileSync(pkg.manifest))
  save(join(data,'extension-resources.json'), {version:1, sources:[
    {role, project:'game', alias:'demo', identity, store:'depot1', directory:store, enabled:true, ...changes}
  ]})
}
function start(status = 200) {
  const token = readFileSync(join(serverDir,'admin.token'),'utf8').trim()
  return new Promise((resolve,reject) => {
    const req = request(serverUrl+'/api/v1/projects/game/start', {method:'POST',
      ca:readFileSync(join(serverDir,'cert.pem')), headers:{authorization:'Bearer '+token,'Content-Type':'application/json'}
    }, res => {
      let text = ''
      res.setEncoding('utf8')
      res.on('data', chunk => text += chunk)
      res.on('end', () => {
        try {
          assert.equal(res.statusCode, status, text)
          assert(!text.includes('external store'))
          resolve(status === 200 ? JSON.parse(text) : text)
        } catch (e) { reject(e) }
      })
    })
    req.on('error',reject).end('{}')
  })
}
async function terminal(p, status = 'succeeded') {
  const id = p.runs[0].run_id
  const result = await until(() => {
    const run = cli('status',id)
    return ['failed','lost','cancelled','succeeded'].includes(run.status) && run
  },60000)
  assert.equal(result.status,status,JSON.stringify(result))
  if (status !== 'succeeded') {
    assert.equal(existsSync(join(next,'work',result.attempt_id,'assets')),false)
    assert.deepEqual(cli('artifacts',id),[])
    return
  }
  const out = join(dir,id)
  cli('download',id,'result','--out',out)
  return readFileSync(out,'utf8')
}
let depot
try {
  node(resolve('sdk/bundle.mjs'), 'kit')
  mkdirSync(join(input,'sub'),{recursive:true})
  writeFileSync(join(input,'binary'),Buffer.from([255,0,254]))
  const v1 = publish('red')
  const pkg = node('kit/package.mjs','source','lab.snapshot','1.0.0','kit/snapshot/source.js','pkg')
  save(join(dir,'cases.json'), {version:1, kind:'source', cases:[
    {provider:'snapshot',source:'demo',ref:'main',expect:v1}
  ]})
  assert(node('kit/check.mjs','pkg','--cases','cases.json','--json').ok)
  install(serverDir,pkg)
  allow(serverDir,pkg)
  save(join(serverDir,'projects.json'),{projects:[{name:'game',file:'game.yml'}]})
  depot = await setupLode(join(dir,'lode'))
  Object.assign(process.env,depot.env)
  const repo = join(dir,'repo')
  mkdirSync(repo)
  const git = (...args) => run('git','-C',repo,'-c','user.name=Smelter test','-c','user.email=test@example.invalid',
    '-c','commit.gpgsign=false',...args)
  git('init','-b','main')
  writeFileSync(join(repo,'version'),'code')
  git('add','version')
  git('commit','-m','initial')
  const sources = [source, {kind:'git',url:repo,path:'code'}, {kind:'lode',url:depot.url,path:'lode'}]
  const command = [process.execPath,'-e',`const fs=require('fs')
    if(fs.readFileSync('assets/binary').toString('hex')!=='ff00fe')throw Error()
    fs.writeFileSync('result',process.argv.slice(1).map(x=>fs.readFileSync(x,'utf8')).join('-'))`,
    'assets/sub/marker','code/version','lode/marker.txt']
  const plan = {version:1,sources,jobs:{build:{command,artifacts:['result']}}}
  project(plan)
  await h.startServer()
  const old = process.env.SMELTER_OLD_AGENT
  if (old) {
    install(join(dir,'agent-old'),pkg)
    h.startAgent('old',[],old)
    await until(() => cli('queue').agents.length === 1)
  }
  const first = await start()
  const pin = first.plan.sources[0]
  assert.equal(pin.revision,v1.revision)
  assert.equal(pin.tree_sha256,v1.tree_sha256)
  assert.match(pin.provider,/^snapshot:game:[0-9a-f]{64}$/)
  if (old) await until(() => cli('queue').waiting.find(w =>
    w.run_id === first.runs[0].run_id && w.reasons.includes('protocol')))
  install(agentDir,pkg)
  allow(agentDir,pkg)
  const agent = h.startAgent()
  assert.equal(await terminal(first),'red-code-one')
  await h.stop(agent)
  depot.advance()
  const v2 = publish('blue')
  assert.notEqual(v1.revision,v2.revision)
  rmSync(input,{recursive:true})
  assert(!existsSync(next))
  install(next,pkg)
  allow(next,pkg)
  h.startAgent('next')
  const replay = cli('retry',first.pipeline_id)
  assert.deepEqual(replay.plan,first.plan)
  assert.equal(await terminal(replay),'red-code-one')
  assert.equal(await terminal(await start()),'blue-code-two')
  assert(!existsSync(join(next,'extension-sources')))

  for (const bad of [{...source,provider:pin.provider},{...source,provider:'other'},
      {...sources[1],provider:'snapshot'}]) {
    project({...plan,sources:[bad]})
    await start(422)
  }
  const only = {version:1,sources:[source],jobs:{build:{command:[process.execPath,'-e',
    "require('fs').copyFileSync('assets/sub/marker','result')"], artifacts:['result']}}}
  project(only)
  for (const patch of [{enabled:false},{role:'agent'},{project:'other'},{alias:'other'}]) {
    allow(serverDir,pkg,patch)
    await start(422)
  }
  allow(serverDir,pkg)
  for (const patch of [{enabled:false},{store:'other'}]) {
    allow(next,pkg,patch)
    await terminal(await start(),'failed')
  }
  allow(next,pkg)
  const marker = join(store,'objects',createHash('sha256').update('blue').digest('hex'))
  writeFileSync(marker,'fake')
  await terminal(await start(),'failed')
  rmSync(marker)
  await terminal(await start(),'failed')
  writeFileSync(marker,'blue')
  const index = join(store,'indexes',v2.revision)
  const valid = readFileSync(index)
  writeFileSync(index,'{}')
  await start(422)
  writeFileSync(index,valid)
  assert.equal(await terminal(await start()),'blue')

  project({...only,isolated:true,jobs:{build:{command:['/bin/sh','-ec',
    'test ! -e ../extension-resources.json && test ! -e assets/objects && cat assets/sub/marker >result'],
    artifacts:['result']}}})
  const isolated = await start()
  await until(() => cli('queue').waiting.find(w => w.run_id === isolated.runs[0].run_id && w.reasons.includes('isolation')))
  const image = process.env.SMELTER_TEST_IMAGE
  if (image) {
    const data = join(dir,'agent-isolated')
    install(data,pkg)
    allow(data,pkg)
    h.startAgent('isolated',['--isolation-image', image])
    assert.equal(await terminal(isolated),'blue')
  } else cli('cancel',isolated.runs[0].run_id)

  writeFileSync(join(dir,'stall.js'),readFileSync(pkg.module,'utf8')+'\nextension.sync=()=>{for(;;){}}')
  const stall = node('kit/package.mjs','source','lab.wait','1.0.0','stall.js','wait')
  for (const data of [serverDir,next]) {
    install(data,stall)
    allow(data,stall)
  }
  project({...only,sources:[{...source,extension:'lab.wait'}]})
  const pending = await start()
  const id = pending.runs[0].run_id
  await until(() => cli('status',id).status === 'running')
  cli('cancel',id)
  await terminal(pending,'cancelled')
  await until(() => !readdirSync(next).some(name=>name.startsWith('.tmp')))
  console.log('Snapshot + Git + Lode OK: new agent, replay, permissions, corruption, cancellation, '+
    (image?'container':'isolation scheduling')+(old?', legacy gate':''))
} finally {
  try { await depot?.cleanup() } finally { await h.cleanup() }
}
