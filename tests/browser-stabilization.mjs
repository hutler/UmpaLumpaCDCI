// Optional acceptance. Set NODE_PATH to a disposable playwright-core installation
// and SMELTER_CHROME to a local Chromium executable. No external server required.
import assert from 'node:assert/strict';
import {createHash, randomUUID} from 'node:crypto';
import {readFileSync, unlinkSync, writeFileSync} from 'node:fs';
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
  assert.equal(p.project,'demo');
  assert.ok(p.runs.every(r=>r.project==='demo'));
  const original=p.runs.find(r=>r.name==='build').run_id;
  await until(()=>cli('logs',original).text.includes('original'));
  await h.stop(first);
  await until(()=>cli('status',original).status==='lost');
  writeFileSync(gate,'ok');
  const second=h.startAgent('second');
  await until(()=>cli('details',p.pipeline_id).status==='succeeded');
  const {runs}=cli('details',p.pipeline_id);
  assert.equal(runs.length,3);
  assert.ok(runs.every(r=>r.project==='demo'));
  const completed=runs.find(r=>r.name==='build' && r.status==='succeeded');
  assert.equal(completed.job_id,runs.find(r=>r.run_id===original).job_id);
  await h.stop(second);
  await until(()=>cli('queue').offline_total===2);
  browser=await chromium.launch({executablePath:process.env.SMELTER_CHROME,headless:true});
  await checkQueue(browser, runs.find(r=>r.run_id===original).agent_id);
  await checkProjects(browser,gate);
  await checkHistory(browser,completed);
  await checkDownloads(browser,completed);
  const queued=cli('run','--',process.execPath,'--version').run_id;
  for(let i=0;i<201;i++) cli('run','--',process.execPath,'--version');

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
    assert.ok((await item.innerText()).includes('Attempt '+r.attempt_id.slice(0,8)));
    await item.click();
    await page.locator('pre').filter({hasText:r.run_id===original?'original':r.name==='verify'?'verified':'resumed'}).waitFor();
    const ids=page.getByTestId('attempt-ids');
    await ids.filter({hasText:r.attempt_id}).waitFor();
    assert.ok((await ids.textContent()).includes(r.run_id));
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

async function checkQueue(browser,id) {
  const task=cli('run','--',process.execPath,'--version').run_id;
  assert.equal(cli('status',task).project,undefined);
  const page=await browser.newPage({ignoreHTTPSErrors:true});
  const errors=[];
  page.on('pageerror',err=>errors.push(err.message));
  page.setDefaultTimeout(15000);
  const panel=page.getByTestId('queue-wait');
  const slot=page.locator('[data-offline-id="'+id+'"]');
  const narrow=async width=>{
    await page.setViewportSize({width,height:900});
    assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),'overflow at '+width);
  };
  await page.goto(serverUrl+'/runs/'+task);
  await page.locator('#token').fill(readFileSync(join(serverDir,'reader.token'),'utf8').trim());
  await page.locator('#token').press('Enter');
  await slot.filter({hasText:'start the agent manually with its existing profile'}).waitFor();
  assert.equal(await page.getByTestId('run-project').count(),0);
  assert.match(await slot.innerText(),/Last contact .* UTC/);
  for(const width of [1440,390]) await narrow(width);

  // Only replace the independent read-only queue response. The run is real.
  const waiting={run_id:task,wait_ms:1000,reasons:['no_agents']};
  let response={agents:[],waiting:[waiting]};
  const endpoint='**/api/v1/queue';
  await page.route(endpoint,route=>response?route.fulfill({json:response}):route.fulfill({status:503}));
  await panel.filter({hasText:'Last contact unknown'}).waitFor(); // 1.2.1
  response.offline_agents=[{id,last_seen_ms:null,draining:false,revoked:true}];
  await slot.filter({hasText:'Registration revoked'}).waitFor();
  assert.doesNotMatch(await slot.innerText(),/start the agent/i);
  const other=randomUUID();
  response={agents:[id,other].map(id=>({id,os:'windows',labels:[],busy:false,isolation:false})),waiting:[waiting]};
  for(const [reason,advice] of [['busy','Wait for a matching agent'],['maintenance','maintenance window'],
    ['dependencies','Check the earlier steps'],['labels','Compare job requirements']]){
    waiting.reasons=[reason];
    await panel.filter({hasText:advice}).waitFor();
  }
  waiting.reasons=['disk'];
  waiting.disk={agent_id:other,required_mb:4096,available_mb:123,measured_at_ms:1700000000000};
  const disk=page.getByTestId('queue-disk');
  await disk.filter({hasText:'Free 123 MiB'}).waitFor();
  const text=await disk.innerText();
  assert.ok(text.includes(other) && !text.includes(id));
  assert.match(text,/Required 4096 MiB/);
  assert.match(text,/2023-11-14 22:13:20 UTC/);
  for(const width of [390,1440]) await narrow(width);
  waiting.disk.available_mb=waiting.disk.measured_at_ms=null;
  await disk.filter({hasText:'Free unknown'}).waitFor();
  assert.match(await disk.innerText(),/Measured unknown/);
  response=null;
  await page.getByText(/Queue details unavailable/).waitFor();
  assert.equal(await panel.count(),0);
  await page.unroute(endpoint);
  await slot.waitFor();
  const returned=h.startAgent();
  const done=await until(()=>{const run=cli('status',task);return run.status==='succeeded' && run});
  assert.equal(done.agent_id,id);
  await panel.waitFor({state:'detached'});
  await page.locator('.detail .succeeded').waitFor();
  await h.stop(returned);
  await until(()=>cli('queue').offline_total===2);
  assert.deepEqual(errors,[]);
  await page.close();
  console.log('Queue, offline contacts, legacy API, revoked agent, single disk sample, 390/1440 and real reconnect passed');
}

async function connect(browser,role,id,prepare) {
  const page=await browser.newPage({ignoreHTTPSErrors:true});
  page.setDefaultTimeout(15000);
  await prepare?.(page);
  await page.goto(serverUrl+'/runs/'+id);
  await page.locator('#token').fill(readFileSync(join(serverDir,role+'.token'),'utf8').trim());
  await page.locator('#token').press('Enter');
  return page;
}

async function checkProjects(browser,gate) {
  const ids={};
  for(const name of ['demo','empty']) {
    const result=cli('--role','operator','start',name);
    const id=result.runs.find(run=>run.name==='build').run_id;
    ids[name]=id;
    assert.equal(cli('--role','reader','details',result.pipeline_id).project,name);
    assert.equal(cli('queue').waiting.find(row=>row.run_id===id).project,name);
    assert.equal(cli('list').find(row=>row.run_id===id).project,name);
  }
  const reader=await connect(browser,'reader',ids.empty);
  const operator=await connect(browser,'operator',ids.demo);
  const cancel=page=>page.getByRole('button',{name:'Cancel run'});
  const check=async(page,project)=>{
    await page.getByTestId('run-project').filter({hasText:'Project '+project}).waitFor();
    await page.getByTestId('queue-wait').filter({hasText:'Project '+project}).waitFor();
    for (const [name,id] of Object.entries(ids)) {
      await page.locator('nav a[href="/runs/'+id+'"] .run-project').filter({hasText:name}).waitFor();
    }
    for(const width of [390,1440]) {
      await page.setViewportSize({width,height:900});
      assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),'project width '+width);
    }
  };
  await check(reader,'empty');
  await check(operator,'demo');
  assert.equal(await cancel(reader).count(),0);
  unlinkSync(gate);
  const worker=h.startAgent();
  await operator.locator('.detail .running').waitFor();
  await until(()=>cli('logs',ids.demo).text.includes('original'));
  assert.equal(cli('status',ids.demo).project,'demo');
  writeFileSync(gate,'ok');
  await cancel(operator).click();
  await operator.locator('.detail .cancelled').waitFor();
  await reader.locator('.detail .succeeded').waitFor();
  assert.equal(cli('status',ids.empty).status,'succeeded');
  await operator.getByRole('button',{name:'Retry pipeline'}).click();
  await operator.waitForURL(url=>!url.pathname.endsWith(ids.demo));
  await operator.getByTestId('run-project').filter({hasText:'Project demo'}).waitFor();
  const retry=operator.url().split('/').at(-1);
  assert.equal(cli('status',retry).project,'demo');
  await until(()=>cli('details',cli('status',retry).pipeline_id).status==='succeeded');
  await h.stop(worker);
  await reader.close();
  await operator.close();
  console.log('Registered project identity passed on two identical job names, reader, operator, cancel and retry');
}

async function checkHistory(browser,completed) {
  // Keep the selected run and its actual log. Only the list pages are fixtures.
  const id=n=>String(n).padStart(8,'0')+'-0000-4000-8000-000000000000';
  let high=300, fail=false;
  const cursors=[];
  const page=await connect(browser,'reader',completed.run_id,async page=>{
    await page.route('**/api/v1/runs?**',async route=>{
      const before=new URL(route.request().url()).searchParams.get('before');
      if(!before && fail){fail=false;return route.abort();}
      const last=before ? parseInt(before,10)-1 : high;
      if(before) cursors.push(before);
      const rows=Array.from({length:Math.min(last,200)},(_,i)=>({...completed,project:undefined,run_id:id(last-i)}));
      await route.fulfill({json:rows});
    });
  });
  const nav=page.locator('nav a');
  await page.getByRole('button',{name:'Load earlier runs'}).click();
  await until(async()=>await nav.count()===300);
  assert.equal(await nav.locator('.run-project').count(),0);
  fail=true;
  high=501;
  await until(async()=>await nav.count()===501);
  assert.deepEqual(cursors,[id(101),id(302)]);
  assert.deepEqual(await nav.evaluateAll(links=>links.map(a=>a.pathname)),Array.from({length:501},(_,i)=>'/runs/'+id(501-i)));
  assert.ok(page.url().endsWith(completed.run_id));
  await page.locator('pre').filter({hasText:'resumed'}).waitFor();
  await page.close();
  console.log('201 new runs during reconnect, 501/501 in order, selection and log retained');
}

async function checkDownloads(browser,completed) {
  const body=Buffer.from('QA test package');
  const sha256=createHash('sha256').update(body).digest('hex');
  const initial={id:randomUUID(),project:'demo',channel:'qa',action:'assign',actor:'publisher',created_at:Date.now(),
    run_id:completed.run_id,attempt_id:completed.attempt_id,pipeline_id:completed.pipeline_id,available:true,
    active:true,package:'current.zip',size:body.length,sha256};
  const previous={...initial,id:randomUUID(),package:'previous.zip',active:false};
  const large={...previous,id:randomUUID(),package:'large.zip',size:505*1024*1024};
  const downloads=[],requests=[];
  let head=initial;
  const page=await connect(browser,'reader',completed.run_id, async page=>{
    page.on('download',item=>downloads.push(item.suggestedFilename()));
    await page.route('**/api/v1/channels?**',route=>route.fulfill({json:{
      heads:[head],history:{items:[head,previous,large],next:null},green:{items:[],next:null},
    }}));
    await page.route('**/api/v1/channels/*/download',async route=>{
      const {promise,resolve}=Promise.withResolvers();
      requests.push({id:route.request().url().split('/').at(-2),release:resolve});
      await promise;
      await route.fulfill({body,headers:{'content-length':String(body.length),'x-smelter-sha256':sha256}});
    });
  });
  const button=name=>page.getByRole('button',{name,exact:true});
  const previousButton=page.locator('.entry').filter({hasText:'previous.zip'}).getByRole('button',{name:'Download',exact:true});
  const transfer=page.getByTestId('package-transfer');
  await button('Channels').click();
  const info=await page.locator('.entry').filter({hasText:'large.zip'}).innerText();
  assert.ok(info.includes(sha256) && info.includes('smelter --role reader fetch '+large.id));
  assert.ok(info.includes('Browser checks size only'));
  await previousButton.click();
  await transfer.filter({hasText:previous.id}).waitFor();
  await transfer.getByRole('progressbar').waitFor();
  await until(()=>requests.length===1);
  await button('Cancel download').click();
  await page.getByText('Download cancelled.').waitFor();
  requests[0].release();
  await button('Download package').click();
  await until(()=>requests.length===2);
  head={...initial,id:randomUUID(),package:'new-head.zip'};
  await page.locator('#review h1').filter({hasText:'new-head.zip'}).waitFor();
  assert.ok((await transfer.innerText()).includes(initial.id));
  requests[1].release();
  await until(()=>downloads.length===1);
  await previousButton.click();
  await until(()=>requests.length===3);
  requests[2].release();
  await until(()=>downloads.length===2);
  await previousButton.click();
  await until(()=>requests.length===4);
  await button('Runs').click();
  await transfer.waitFor({state:'detached'});
  requests[3].release();
  await delay(500);
  assert.deepEqual(requests.map(r=>r.id),[previous.id,initial.id,previous.id,previous.id]);
  assert.deepEqual(downloads,['current.zip','previous.zip']);
  await page.close();
  console.log('QA download identity, old assignment, head switch, cancellation and navigation passed');
}
