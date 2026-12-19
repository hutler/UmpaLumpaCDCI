// Real local registry, source resolver, two kinds of worker and frozen retries.
import assert from 'node:assert/strict';
import {execFileSync, spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {existsSync, mkdirSync, readFileSync, writeFileSync} from 'node:fs';
import {request} from 'node:https';
import {join} from 'node:path';
import {createRequire} from 'node:module';
import {setup, until} from './harness.mjs';
import {setupLode} from './lode.mjs';
import {wrongRevision,textLimit,textOver,frameOver} from './sdk-vectors.mjs';

const h = await setup();
const {dir, agentDir, serverDir, serverUrl, cli} = h;
const sdk = join(import.meta.dirname, '..', 'sdk');
const image = process.env.SMELTER_TEST_IMAGE;
const save = (name, value) => writeFileSync(join(serverDir, name), JSON.stringify(value));
const run = (bin, ...args) => execFileSync(bin, args, {
  cwd: dir, windowsHide: true, timeout: 30000, encoding: 'utf8', stdio: ['ignore','pipe','pipe'],
});
const extension = (data, ...args) => run(h.bin('smelter'), '--data-dir', data, 'extension', ...args, '--confirm');
function pack(kind, version, file = join(sdk,'examples',kind+'.js')) {
  return JSON.parse(run(process.execPath,join(sdk,'package.mjs'),kind,'example.'+kind,version,file,
    join(dir,kind+'-'+version)));
}
function install(data, pkg, action='install') {
  extension(data,action,'--manifest',pkg.manifest,'--module',pkg.module,'--sha256',pkg.sha256);
}
const project = join(serverDir,'game.yml');
const root = data => join(data,'extension-sources','demo');
function seed(data) {
  for (const rev of ['refs','v1','v2']) mkdirSync(join(root(data),rev),{recursive:true});
  writeFileSync(join(root(data),'refs','main'),'v1\n');
  for (const rev of ['v1','v2']) writeFileSync(join(root(data),rev,'asset'),rev);
}
function post(path, status=200, body={}) {
  const token = readFileSync(join(serverDir,'admin.token'),'utf8').trim();
  return new Promise((resolve,reject) => {
    const req = request(serverUrl+'/api/v1/'+path,{method:'POST',ca:readFileSync(join(serverDir,'cert.pem')),
      headers:{authorization:'Bearer '+token,'Content-Type':'application/json'}},res=>{
      let text='';
      res.setEncoding('utf8');
      res.on('data',s=>text+=s);
      res.on('end',()=>{
        try {
          assert.equal(res.statusCode,status,path+' '+text);
          resolve(status===200 ? JSON.parse(text) : text);
        } catch(e) { reject(e); }
      });
    });
    req.on('error',reject).end(JSON.stringify(body));
  });
}
const start = (status=200) => post('projects/game/start',status);
const terminal = async (p,status='succeeded') => {
  const result = await until(()=>{
    const value = cli('details',p.pipeline_id);
    return ['failed','lost','cancelled','succeeded'].includes(value.status) && value;
  },60000);
  assert.equal(result.status,status,JSON.stringify(result.runs));
  return result;
};
const task = (p,name='convert') => p.runs.find(r=>r.name===name);
async function browserRun(p, scenario, role='reader') {
  if (!process.env.SMELTER_RUNS_BROWSER) return;
  const {chromium}=createRequire(import.meta.url)('playwright-core');
  const browser=await chromium.launch({executablePath:process.env.SMELTER_CHROME,headless:true});
  try {
    const errors=[];
    const page=await browser.newPage({ignoreHTTPSErrors:true});
    page.setDefaultTimeout(15000);
    page.on('pageerror',err=>errors.push(err.message));
    const run=task(p) ?? p.runs[0];
    await page.goto(serverUrl+'/runs/'+run.run_id);
    await page.locator('#token').fill(readFileSync(join(serverDir,role+'.token'),'utf8').trim());
    await page.locator('#token').press('Enter');
    await scenario(page);
    for (const width of [390,1440]) {
      await page.setViewportSize({width,height:900});
      assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth),width);
      assert.ok(await page.getByTestId('module-pin').evaluateAll(cards=>cards.every(c=>c.scrollWidth<=c.clientWidth)));
    }
    if(role==='reader') assert.equal(await page.getByText('Retry pipeline').count(),0);
    assert.deepEqual(errors,[]);
  } finally { await browser.close(); }
}
const result = async p => {
  const done=await terminal(p);
  const {run_id,exit_code}=task(done);
  assert.equal(exit_code,0);
  assert.match(cli('logs',run_id).text,/Extension step finished with exit code 0/);
  const out=join(dir,run_id);
  cli('download',run_id,'result','--out',out);
  return readFileSync(out,'utf8');
};
let depot;
try {
  const invalidWorker=spawnSync(h.bin('smelter-agent'),['--smelter-extension-worker'],{
    input:Buffer.from([0,0,0,1,123]),encoding:'utf8',timeout:5000,windowsHide:true,
  });
  assert.equal(invalidWorker.status,1);
  assert.equal(invalidWorker.stderr,'');
  const repo = join(dir,'repo');
  mkdirSync(repo);
  const git=(...args)=>run('git','-C',repo,'-c','user.name=Smelter test','-c','user.email=test@example.invalid',
    '-c','commit.gpgsign=false',...args).trim();
  git('init','-b','main');
  const commit=value=>{
    writeFileSync(join(repo,'version'),value);
    git('add','version');
    git('commit','-m',value);
    return git('rev-parse','HEAD');
  };
  const revision=commit('code');
  const sources=[
    {kind:'git',url:repo,path:'code'},
    {kind:'extension',extension:'example.source',url:'demo',path:'assets'},
  ];
  if (process.env.LODED || !spawnSync('loded',['--version'],{windowsHide:true}).error) {
    depot=await setupLode(join(dir,'depot'));
    Object.assign(process.env,depot.env);
    sources.push({kind:'lode',url:depot.url,path:'lode'});
  }
  const files=['code/version','assets/asset',...(depot?['lode/marker.txt']:[])];
  const build=[process.execPath,'-e',`const fs=require('fs');fs.writeFileSync('input.txt',
    process.argv.slice(1).map(p=>fs.readFileSync(p,'utf8')).join('-'))`,...files];
  const plan={version:1,sources,jobs:{
    build:{command:build,artifacts:['input.txt']},
    convert:{needs:['build'],inputs:[{from:'build',path:'input.txt'}],
      step:{extension:'example.step',recipe:'uppercase'},artifacts:['result'],timeout_secs:30},
  }};
  save('projects.json',{projects:[{name:'game',file:'game.yml'}]});
  save('game.yml',plan);
  const source=pack('source','1.0.0'), step=pack('step','1.0.0');
  for (const data of [serverDir,agentDir]) {
    seed(data);
    install(data,source);
  }
  install(serverDir,step);
  assert.equal(cli('check-projects','--resolve').ok,true);
  assert.throws(()=>cli('pipeline',project));
  await h.startServer();
  let agent=h.startAgent();
  await until(()=>cli('queue').agents.length===1);
  const first=await start();
  assert.equal(first.plan.sources[0].revision,revision);
  const snapshot=first.plan.sources[1];
  assert.equal(snapshot.revision,'v1');
  const digest=b=>createHash('sha256').update(b).digest();
  const rec=Buffer.alloc(17);
  rec.writeUInt32BE(5);
  rec.write('asset',4);
  rec.writeBigUInt64BE(2n,9);
  assert.equal(snapshot.tree_sha256,digest(Buffer.concat([rec,digest('v1')])).toString('hex'));
  assert.equal(snapshot.pin.sha256,source.sha256);
  assert.equal(first.plan.jobs.convert.step.pin.sha256,step.sha256);
  for(const unsafe of [{url:'../cache'}, {branch:'../../credentials'}, {path:'../private'},
      {extension:'../../evil.js'}, {permissions:['receiver.write']}, {pin:snapshot.pin}]) {
    save('game.yml',{...plan,sources:[{...sources[1],...unsafe}]});
    await start(422);
  }
  save('game.yml',plan);
  await post('pipelines',400,first.plan);
  const partial=cli('queue').agents[0].id;
  const empty=h.startAgent('empty');
  await until(()=>cli('queue').agents.length===2);
  const waiting=await until(()=>cli('queue').waiting.find(w=>
    w.run_id===task(first).run_id && w.reasons.includes('extension')));
  assert.equal(waiting.extension_agent_id,partial);
  assert.deepEqual(waiting.missing_extensions,[first.plan.jobs.convert.step.pin]);
  assert.equal(waiting.extension_wire,1);
  await browserRun(first,async page=>{
    const wait=page.getByTestId('queue-wait');
    await wait.getByText(partial).waitFor();
    await wait.getByText(step.sha256).waitFor();
    assert.equal(await wait.getByText(source.sha256).count(),0);
  });
  await h.stop(empty);
  await h.stop(agent);
  install(agentDir,step);
  agent=h.startAgent();
  const one='CODE-V1'+(depot?'-ONE':'');
  assert.equal(await result(first),one);
  commit('next');
  depot?.advance();
  for(const data of [serverDir,agentDir]) writeFileSync(join(root(data),'refs','main'),'v2');
  const v2=join(dir,'step2.js');
  writeFileSync(v2,`const extension={run(input,resources){
    if(typeof process!=="undefined" || typeof require!=="undefined" || typeof fetch!=="undefined" ||
      Object.keys(resources).join()!=="text" || Object.keys(input.input).sort().join()!=="attempt_id,bytes,run_id,sha256")
      throw Error();
    if(input.recipe==="wait"){for(;;){}}
    if(input.recipe==="wrong")return {exit_code:0,files:{unexpected:"wrong"}};
    if(input.recipe==="fail")return {exit_code:17,files:{}};
    if(input.recipe==="throw")throw Error('private-error-canary');
    if(input.input.attempt_id===input.attempt_id||input.input.run_id===input.run_id)throw Error();
    return {exit_code:0,files:{result:"2-"+resources.text.toUpperCase()}};
  }}`);
  const update=pack('step','2.0.0',v2);
  await h.stop(agent);
  for(const data of [serverDir,agentDir]) install(data,update,'update');
  agent=h.startAgent();
  const replay=cli('retry',first.pipeline_id);
  assert.deepEqual(replay.plan,first.plan);
  assert.equal(await result(replay),one);
  const saved=cli('--role','reader','details',replay.pipeline_id);
  assert.deepEqual(saved.plan,first.plan);
  for (const run of saved.runs) assert.equal(run.capabilities.extensions,undefined);
  assert.doesNotMatch(JSON.stringify(saved),new RegExp(update.sha256));
  await browserRun(saved,async page=>{
    const cards=page.getByTestId('module-pin');
    for (const value of ['example.step','uppercase','example.source',step.sha256,source.sha256,snapshot.tree_sha256])
      await cards.getByText(value,{exact:true}).waitFor();
    assert.equal(await cards.getByText(update.sha256).count(),0);
    assert.doesNotMatch((await cards.allTextContents()).join(''),/assets|private|extension-sources/);
  });
  const next=await start();
  const two='NEXT-V2'+(depot?'-TWO':'');
  assert.equal(await result(next),'2-'+two);
  assert.equal(next.plan.jobs.convert.step.pin.version,'2.0.0');
  if (process.env.SMELTER_RUNS_BROWSER) {
    await browserRun(next,async page=>{
      const retry=page.getByRole('button',{name:'Retry pipeline'});
      await retry.waitFor();
      extension(serverDir,'disable','example.step');
      const conflict=page.waitForResponse(r=>r.url().endsWith('/retry') && r.status()===409);
      await retry.click();
      await conflict;
      await page.getByRole('status').getByText(update.sha256).waitFor();
      await retry.waitFor({state:'hidden'});
    },'admin');
  } else extension(serverDir,'disable','example.step');
  await post('pipelines/'+next.pipeline_id+'/retry',409);
  await start(422);
  extension(serverDir,'enable','example.step');
  writeFileSync(join(root(agentDir),'v2','asset'),'damaged');
  const failed=await terminal(await start(),'failed');
  const damaged=task(failed,'build');
  assert.match(damaged.reason,/frozen tree mismatch/);
  assert.equal(existsSync(join(agentDir,'work',damaged.attempt_id,'assets')),false);
  writeFileSync(join(root(agentDir),'v2','asset'),'v2');
  plan.isolated=true;
  plan.jobs.build.command=['/bin/sh','-ec','test ! -e code/.git && test ! -e ../agent.json && cat assets/asset >input.txt'];
  save('game.yml',plan);
  const review=await start();
  await until(()=>cli('queue').waiting.find(w=>w.run_id===task(review,'build').run_id && w.reasons.includes('isolation')));
  if(image) {
    const isolated=join(dir,'agent-isolated');
    seed(isolated);
    install(isolated,source);
    install(isolated,update);
    h.startAgent('isolated',['--isolation-image',image]);
    assert.equal(await result(review),'2-V2');
    assert.equal(existsSync(join(isolated,'cache','trusted')),false);
  } else cli('cancel',task(review,'build').run_id);
  // Exercise terminal transitions without re-syncing the three checkouts.
  delete plan.isolated;
  plan.sources=[];
  plan.jobs.build.command=[process.execPath,'-e',"require('fs').writeFileSync('input.txt','test')"];
  for(const behavior of ['wrong','fail','throw','timeout','cancel']) {
    plan.jobs.convert.step.recipe=['wrong','fail','throw'].includes(behavior)?behavior:'wait';
    plan.jobs.convert.timeout_secs=behavior==='timeout'?1:30;
    save('game.yml',plan);
    const p=await start();
    if(behavior==='cancel') {
      const id=task(p).run_id;
      await until(()=>cli('status',id).status==='running' && cli('logs',id).text.includes('step started'));
      cli('cancel',id);
    }
    const stopped=task(await terminal(p,behavior==='cancel'?'cancelled':'failed'));
    if(behavior==='fail')assert.equal(stopped.exit_code,17);
    if(behavior==='timeout')assert.match(stopped.reason,/timeout|timed out/);
    if(behavior==='wrong')assert.match(stopped.reason,/undeclared/);
    if(behavior==='throw')assert.doesNotMatch(JSON.stringify(stopped)+cli('logs',stopped.run_id).text,/private-error-canary/);
    assert.deepEqual(cli('artifacts',stopped.run_id),[]);
  }
  // Same malformed source and UTF-8/transport boundaries as the unpacked SDK.
  const invalid=join(dir,'invalid-source.js');
  writeFileSync(invalid,readFileSync(source.module,'utf8')+'\n'+wrongRevision);
  install(serverDir,pack('source','2.0.0',invalid),'update');
  save('game.yml',{...plan,sources:[sources[1]]});
  await start(422);
  extension(serverDir,'rollback','example.source');
  plan.jobs.convert.step.recipe='uppercase';
  plan.jobs.convert.timeout_secs=30;
  for (const [i,js] of [textLimit,textOver,frameOver].entries()) {
    await h.stop(agent);
    const file=join(dir,'boundary.js');
    writeFileSync(file,js);
    const pkg=pack('step','3.0.'+i,file);
    for (const data of [serverDir,agentDir]) install(data,pkg,'update');
    agent=h.startAgent();
    plan.jobs.convert.artifacts=i===2?['one','two','three','four']:['result'];
    save('game.yml',plan);
    const p=await start();
    if (!i) assert.equal(await result(p),'я'.repeat(8192));
    else {
      const failed=task(await terminal(p,'failed'));
      assert.match(failed.reason,i===1?/step output verification failed/:/step extension failed/);
      assert.deepEqual(cli('artifacts',failed.run_id),[]);
    }
  }
  // A corrupt local registry must disable the extensions without disabling
  // ordinary command jobs. Misconfigured workers must not report stale pins.
  await h.stop(agent);
  writeFileSync(join(agentDir,'extensions.json'),'{bad registry');
  h.startAgent();
  await until(()=>cli('queue').agents.some(a=>!a.isolation));
  const unavailable=await start();
  await until(()=>cli('queue').waiting.find(w=>w.run_id===task(unavailable).run_id &&
    w.reasons.includes('extension')));
  cli('cancel',task(unavailable).run_id);
  writeFileSync(join(serverDir,'extensions.json'),'{bad registry');
  await start(422);
  save('game.yml',{version:1,jobs:{plain:{command:[process.execPath,'--version']}}});
  const plain=await terminal(await start());
  await browserRun(plain,async page=>{
    await page.locator('.command').filter({hasText:'--version'}).waitFor();
    assert.equal(await page.getByTestId('module-pin').count(),0);
  });
  console.log('M7 source + Git'+(depot?' + Lode':'')+', pinned steps, cancellation, timeout, '+
    (image?'isolated execution':'isolation scheduling')+' passed');
} finally {
  try { await depot?.cleanup(); } finally { await h.cleanup(); }
}
