// Optional acceptance. Set NODE_PATH to a disposable playwright-core installation
// and SMELTER_CHROME to a local Chromium executable. No external server required.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {readFileSync, writeFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {join} from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';
import {setup, until} from './harness.mjs';

const {chromium}=createRequire(import.meta.url)('playwright-core');
const h=await setup();
const {cli,serverDir,serverUrl}=h;
let browser;
try {
  const gate=join(h.dir,'continue');
  const job={version:1,jobs:{
    build:{safe_retry:true,command:[process.execPath,'-e',
      'if(require("fs").existsSync(process.argv[1])) console.log("resumed"); else {console.log("original");setTimeout(()=>{},60000)}',gate]},
    verify:{needs:['build'],command:[process.execPath,'-e','console.log("verified")']},
  }};
  const save=(file,data)=>writeFileSync(join(serverDir,file),JSON.stringify(data));
  for (const name of ['demo','empty']) save(name+'.yml',job);
  save('projects.json',{projects:[{name:'demo',file:'demo.yml'},{name:'empty',file:'empty.yml'}]});
  await h.startServer();
  const first=h.startAgent();
  const p=cli('start','demo');
  const original=p.runs.find(r=>r.name==='build').run_id;
  await until(()=>cli('logs',original).text.includes('original'));
  await h.stop(first);
  await until(()=>cli('status',original).status==='lost');
  writeFileSync(gate,'ok');
  const second=h.startAgent('second');
  await until(()=>cli('details',p.pipeline_id).status==='succeeded');
  const {runs}=cli('details',p.pipeline_id);
  assert.equal(runs.length,3);
  const completed=runs.find(r=>r.name==='build' && r.status==='succeeded');
  assert.equal(completed.job_id,runs.find(r=>r.run_id===original).job_id);
  await h.stop(second);
  const queued=cli('run','--',process.execPath,'--version').run_id;
  for(let i=0;i<201;i++) cli('run','--',process.execPath,'--version');

  browser=await chromium.launch({executablePath:process.env.SMELTER_CHROME,headless:true});
  const page=await browser.newPage({ignoreHTTPSErrors:true});
  page.setDefaultTimeout(15000);
  const errors=[];
  page.on('pageerror',err=>errors.push(err.message));
  page.on('request',req=>{
    if(new URL(req.url()).pathname==='/api/v1/pipelines') errors.push('full pipeline history requested');
  });
  const button=name=>page.getByRole('button',{name,exact:true});
  const link=id=>page.locator('nav a[href="/runs/'+id+'"]');
  const steps=page.getByTestId('pipeline-runs');
  await page.goto(serverUrl+'/runs/'+original);
  await page.locator('#token').fill(readFileSync(join(serverDir,'publisher.token'),'utf8').trim());
  await page.locator('#token').press('Enter');
  await steps.waitFor();
  assert.equal(await steps.locator('button').count(),3);
  for(const r of [completed,runs.find(r=>r.name==='verify'),runs.find(r=>r.run_id===original)]) {
    const item=steps.locator('[data-run-id="'+r.run_id+'"][data-attempt-id="'+r.attempt_id+'"]');
    assert.equal((await item.innerText()).includes('Previous'),r.run_id===original);
    await item.click();
    await page.locator('pre').filter({hasText:r.run_id===original?'original':r.name==='verify'?'verified':'resumed'}).waitFor();
    assert.ok(page.url().endsWith(r.run_id));
  }
  await page.goBack();
  await page.locator('pre').filter({hasText:'verified'}).waitFor();
  await button('Load earlier runs').click();
  await link(original).click();
  await steps.waitFor();
  assert.equal(await steps.locator('button').count(),3);
  await link(queued).click();
  await page.getByTestId('queue-wait').filter({hasText:'No agents online'}).waitFor();
  await page.getByTestId('agent-list').filter({hasText:'0 online'}).waitFor();
  cli('cancel',queued);
  await link(queued).locator('.cancelled').waitFor();
  await button('Alerts · 1').click();
  await delay(2400);
  assert.equal(await page.locator('.notices button').count(),1);
  assert.match(await page.locator('.notices button').innerText(),new RegExp('cancelled.*'+queued.slice(0,8)));
  console.log('Chrome',browser.version(),'201 newer runs, two steps, retry IDs, three logs, back, paging, queue and one alert passed');

  // Delay real empty reads and model a QA change by another publisher.
  let calls=0,inflight=0,max=0,confirms=0;
  const qa={id:randomUUID(),project:'demo',channel:'qa',action:'assign',actor:'publisher',created_at:Date.now(),
    run_id:runs[0].run_id,attempt_id:runs[0].attempt_id,pipeline_id:p.pipeline_id,available:true,
    active:true,package:'demo.zip',size:1024,sha256:'f'.repeat(64)};
  await page.route('**/api/v1/channels*',async route=>{
    const req=route.request();
    if(req.method()==='POST') {
      confirms++;
      if(req.postDataJSON().expected_id!==qa.id) errors.push('wrong expected_id');
      return route.fulfill({status:409,body:'assignment changed'});
    }
    if(new URL(req.url()).searchParams.get('project')!=='demo') return route.continue();
    const n=++calls;
    max=Math.max(max,++inflight);
    try {
      if(n===2) return await route.abort();
      const response=await route.fetch();
      if(n<=3 || n===5) await delay(6000);
      if(n===1) await route.fulfill({response});
      else {
        const query=new URL(req.url()).searchParams;
        if(query.get('limit')!=='25'||query.get('snapshot')!=='true') errors.push('unbounded channel read');
        const older=query.get('before')===qa.id;
        const previous={...qa,id:'previous',active:false,package:'older.zip'};
        await route.fulfill({response,json:{heads:[qa],history:{items:older?[previous]:[qa],next:older?null:qa.id},green:{items:[],next:null}}});
      }
    } finally { inflight--; }
  });
  const sync=page.getByTestId('channel-sync');
  const started=performance.now();
  await button('Channels').click();
  await sync.getByRole('status').waitFor();
  assert.equal(await page.getByText('No package assigned.').count(),0);
  await sync.locator('time').waitFor();
  const firstMs=Math.round(performance.now()-started);
  assert.ok(firstMs>=6000);
  await page.getByText('No package assigned.').waitFor();
  await sync.getByRole('alert').waitFor();
  await page.locator('#review h1').filter({hasText:'demo.zip'}).waitFor();
  await button('Clear channel').click();
  await button('Confirm clear').click();
  await page.getByText('Channel changed. Cancel and review the new version.').waitFor();
  assert.ok(await button('Confirm clear').isDisabled());
  assert.equal(confirms,1);
  await until(()=>calls>=5);
  await page.getByLabel('Project',{exact:true}).selectOption('empty');
  await page.getByText('No package assigned.').waitFor();
  await delay(6300);
  assert.equal(await page.locator('#review h1').count(),0);
  await page.getByLabel('Project',{exact:true}).selectOption('demo');
  await button('Older assignments').click();
  await page.locator('.entry').filter({hasText:'older.zip'}).waitFor();
  assert.equal(await page.locator('#review h1').innerText(),'demo.zip');
  await button('Restore').waitFor();
  await button('Newer assignments').click();
  await page.locator('.entry').filter({hasText:'demo.zip'}).waitFor();
  assert.equal(max,1);
  assert.deepEqual(errors,[]);
  console.log('Channels first response',firstMs,'ms, recovery, stale 409, project switch, max in flight',max);
} finally {
  try { await browser?.close(); } finally { await h.cleanup(); }
}
