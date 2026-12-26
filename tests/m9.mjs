// Optional 1.2.2 distribution. No UE, remote repositories or Horde required.
import assert from 'node:assert/strict';
import {execFileSync, spawnSync} from 'node:child_process';
import {mkdirSync, readFileSync, renameSync, writeFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {join, resolve} from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {setup, until} from './harness.mjs';

const h = await setup();
const {bin,cli,dir,serverDir,serverUrl}=h;
const prior=process.env.SMELTER_M9_FROM;
const previous=name=>prior ? resolve(prior,name+(process.platform==='win32'?'.exe':'')) : bin(name);
const old=previous('smelter');
const run=(file,args)=>execFileSync(file,args,{windowsHide:true,encoding:'utf8',timeout:30000,stdio:'pipe'});
const offline=(...args)=>JSON.parse(run(old,['--data-dir',serverDir,'--json',...args]));
const schema=()=>{
  const db=new DatabaseSync(join(serverDir,'smelter.db'),{readOnly:true});
  try {return db.prepare('PRAGMA user_version').get().user_version;} finally {db.close();}
};
let browser;
try {
  if(prior) assert.equal(run(old,['--version']).trim(),'smelter 1.2.2');
  const repo=join(dir,'trusted');
  mkdirSync(repo);
  const git=(...args)=>run('git',['-C',repo,...args]);
  git('init','-b','main');
  writeFileSync(join(repo,'Probe.uproject'),'{}');
  git('add','Probe.uproject');
  git('-c','user.name=Smelter','-c','user.email=test@example.org','-c','commit.gpgsign=false','commit','-m','test');
  const file=join(dir,'m9.yml');
  const accelerator={provider:'uba',profile:'build',mode:'prefer'};
  const command=['ubt','Probe','Win64','Development','-Project=src/Probe.uproject'];
  const plan={version:1,sources:[{kind:'git',url:repo,branch:'main',path:'src'}],jobs:{build:{command,accelerator}}};
  const save=p=>writeFileSync(file,JSON.stringify(p));
  const secret='PRIVATE_PROFILE_TEST_TOKEN';
  for(const override of [{safe_retry:true},{publish:true},{accelerator:null},{accelerator:{...accelerator,mode:'force'}},
    {accelerator:{...accelerator,url:'https://'+secret}},{accelerator:{...accelerator,pin:{wire:1,version:'1',sha256:'c'.repeat(64)}}},
    {command:[...command,'-UBAForceRemote']}]) {
    save({...plan,jobs:{build:{...plan.jobs.build,...override}}});
    assert.throws(()=>cli('accelerator-project',file));
  }
  save({...plan,isolated:true});
  assert.throws(()=>cli('accelerator-project',file));
  save(plan);
  const id=cli('accelerator-project',file).project;
  assert.match(cli('accelerator-project',join(import.meta.dirname,'../examples/uba.yml')).project,/^[a-f0-9]{64}$/);
  assert.match(id,/^[a-f0-9]{64}$/);
  assert.deepEqual(cli('pipeline',file,'--dry-run').jobs.build.accelerator,accelerator);
  let server=await h.startServer(old);
  const worker=()=>h.startAgent(undefined,[],previous('smelter-agent'));
  let agent=worker();
  const ordinary=async()=>{
    const r=cli('run','--',process.execPath,'--version').run_id;
    await until(()=>cli('status',r).status==='succeeded');
    assert.equal(cli('status',r).accelerator,undefined);
    return r;
  };
  const initial=await ordinary();
  if(prior) assert.throws(()=>cli('pipeline',file));
  await h.stop(agent);
  await h.stop(server);
  const before=join(dir,'before');
  const backup=offline('backup','--out',before);
  assert.equal(schema(),9);
  server=await h.startServer();
  agent=worker();
  await ordinary();
  const pipeline=cli('pipeline',file);
  const rid=pipeline.runs[0].run_id;
  const waiting=()=>cli('queue').waiting.find(w=>w.run_id===rid);
  await until(()=>waiting()?.reasons.some(r=>r.startsWith('accelerator_')));
  if(prior) assert.deepEqual(waiting().reasons,['accelerator_protocol']);
  assert.deepEqual(waiting().accelerator,accelerator);
  assert.equal(cli('status',rid).attempt_id,null);
  assert.equal(schema(),10);
  assert.equal(cli('status',initial).status,'succeeded');
  assert.match(run(bin('smelter'),['--data-dir',serverDir,'--server',serverUrl,'status',rid]),/accelerator=uba\/build/);
  if(process.env.SMELTER_CHROME) {
    const {chromium}=createRequire(import.meta.url)('playwright-core');
    browser=await chromium.launch({executablePath:process.env.SMELTER_CHROME,headless:true});
    const page=await browser.newPage({ignoreHTTPSErrors:true});
    page.setDefaultTimeout(15000);
    await page.goto(serverUrl+'/runs/'+rid);
    await page.locator('#token').fill(readFileSync(join(serverDir,'reader.token'),'utf8').trim());
    await page.locator('#token').press('Enter');
    await page.getByTestId('acceleration').filter({hasText:'UBA · build'}).waitFor();
    await page.getByTestId('queue-wait').filter({hasText:prior?'accelerator API v1':'Accelerator'}).waitFor();
    // Headless display fixture only. Do not write synthetic results to the server.
    await page.route('**/api/v1/runs/'+rid,async route=>{
      const response=await route.fetch();
      const item=await response.json();
      const acceleration={started:true, fallback:false, duration_ms:1234, local:2,
        remote:3, retried:1, cached:null, incomplete:true};
      await route.fulfill({response,json:{...item,acceleration}});
    });
    const panel=page.getByTestId('acceleration');
    await panel.filter({hasText:'Remote 3'}).waitFor();
    assert.match(await panel.innerText(),/Cached —/);
    assert.match(await panel.innerText(),/Partial report/);
    await browser.close();
    browser=undefined;
  }
  await h.stop(agent);
  await h.stop(server);
  if(prior) {
    const downgrade=spawnSync(old,['--data-dir',serverDir,'serve','--listen',new URL(serverUrl).host],
      {windowsHide:true,timeout:10000,encoding:'utf8'});
    assert.ifError(downgrade.error);
    assert.notEqual(downgrade.status,0);
    assert.match(downgrade.stderr,/unsupported server schema 10/);
  }
  const after=join(dir,'after');
  const latest=cli('backup','--out',after);
  renameSync(serverDir,join(dir,'original'));
  cli('restore','--from',after,'--sha256',latest.sha256);
  server=await h.startServer();
  assert.equal(schema(),10);
  const snapshot=cli('details',pipeline.pipeline_id);
  assert.deepEqual(snapshot.plan.jobs.build.accelerator,accelerator);
  assert.ok(!JSON.stringify(snapshot).includes(secret));
  assert.equal(snapshot.runs.length,1);
  assert.equal(snapshot.runs[0].attempt_id,null);
  await h.stop(server);
  renameSync(serverDir,join(dir,'restored'));
  offline('restore','--from',before,'--sha256',backup.sha256);
  await h.startServer(old);
  assert.equal(schema(),9);
  assert.equal(cli('status',initial).status,'succeeded');
  assert.throws(()=>cli('status',rid));
  console.log('Accelerator policies, mixed queue, snapshot guard and offline restore passed');
} finally {
  await browser?.close();
  await h.cleanup();
}
