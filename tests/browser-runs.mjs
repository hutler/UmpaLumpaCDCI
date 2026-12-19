// Optional Chrome acceptance. Point NODE_PATH to playwright-core and
// SMELTER_CHROME to a local Chrome binary. Only a disposable HTTPS server.
import assert from 'node:assert/strict';
import {createHash,randomUUID} from 'node:crypto';
import {readFileSync,writeFileSync,unlinkSync} from 'node:fs';
import {createRequire} from 'node:module';
import {join} from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {setTimeout as delay} from 'node:timers/promises';
import {setup,until} from './harness.mjs';

const {chromium}=createRequire(import.meta.url)('playwright-core');
const h=await setup();
const {serverDir,serverUrl,cli}=h;
const errors=[];
const save=(file,data)=>writeFileSync(join(serverDir,file),JSON.stringify(data));
let browser;
async function login(role,id='',prepare=()=>{}) {
  const page=await browser.newPage({ignoreHTTPSErrors:true});
  page.setDefaultTimeout(20000);
  page.on('pageerror',err=>errors.push(err.message));
  await prepare(page);
  await page.goto(id?serverUrl+'/runs/'+id:serverUrl);
  await page.locator('#token').fill(readFileSync(join(serverDir,role+'.token'),'utf8').trim());
  await page.locator('#token').press('Enter');
  await page.locator('.tabs').waitFor();
  return page;
}
const terminal=(run_id,status='succeeded')=>until(()=>cli('status',run_id).status===status,60000);
const btn=(page,name)=>page.getByRole('button',{name,exact:true});
try {
  browser=await chromium.launch({executablePath:process.env.SMELTER_CHROME,headless:true});
  const first=await h.startServer();
  const empty=await login('operator');
  await empty.getByText('No runs yet',{exact:true}).last().waitFor();
  await empty.getByText(/Ask the administrator/).waitFor();
  assert.equal(await btn(empty,'+ New run').count(),0);
  await empty.close();
  await h.stop(first);

  // Seed the regular 200-run history window on the stopped test database.
  const db=new DatabaseSync(join(serverDir,'smelter.db'));
  try {
    const insert=db.prepare("INSERT INTO runs (run_id,job_id,command,created_at,status,exit_code) VALUES (?,?,?,?,'succeeded',0)");
    db.exec('BEGIN');
    for(let i=0;i<200;i++) insert.run(randomUUID(),randomUUID(),'["node","-v"]',Date.now());
    db.exec('COMMIT');
  } finally { db.close(); }
  save('projects.json',{projects:[{name:'demo',file:'demo.yml'},{name:'release',file:'publish.yml',publish:true}]});
  const marker=join(h.dir,'value');
  save('demo.yml',{version:1,jobs:{build:{command:[process.execPath,'-e',
    'const f=require("fs"); f.copyFileSync(process.argv[1],"build.txt"); f.writeFileSync("crash.dmp","sample")',marker],
    artifacts:['build.txt','crash.dmp']}}});
  save('publish.yml',{version:1,jobs:{publish:{command:[process.execPath,'--version'],publish:true}}});
  await h.startServer();
  const agent=h.startAgent();
  writeFileSync(marker,'first');
  const initial=cli('--role','operator','start','demo');
  const old=initial.runs[0].run_id;
  await terminal(old);
  writeFileSync(marker,'second');
  const repeat=cli('--role','operator','retry',initial.pipeline_id).runs[0].run_id;
  await terminal(repeat);
  const gate=join(h.dir,'finish');
  const payload=process.env.SMELTER_LONG_LINE ? '"🚀я".repeat(180000)' : '"проверка сборки — шаг 42 🚀\\n".repeat(24000)';
  const script='console.log("ready"); const timer=setInterval(()=>{if(require("fs").existsSync(process.argv[1])){clearInterval(timer);console.log('+payload+'+"✓LAST")}},20)';
  const logId=cli('run','--',process.execPath,'-e',script,gate).run_id;
  await until(()=>cli('logs',logId).text.includes('ready'));
  const list=Promise.withResolvers();
  let requests=0,inflight=0,peak=0,logCalls=0;
  const reader=await login('reader',logId,async page=>{
    await page.route('**/api/v1/runs?limit=200*',async route=>{
      const n=++requests;
      peak=Math.max(peak,++inflight);
      try {
        if(n===1){await list.promise;await route.abort();}
        else await route.continue();
      } finally {inflight--}
    });
    await page.route('**/runs/'+logId+'/log?*',async route=>{
      if(++logCalls===2) await route.abort();
      else await route.continue();
    });
  });
  const consoleText=reader.locator('.terminal pre').last();
  await consoleText.filter({hasText:'ready'}).waitFor();
  assert.equal(await btn(reader,'Cancel run').count(),0);
  assert.equal(await btn(reader,'+ New run').count(),0);
  await reader.getByRole('alert').filter({hasText:'Log ·'}).waitFor();
  await until(()=>logCalls>=3);
  assert.equal(requests,1);
  list.resolve();
  await reader.getByRole('alert').filter({hasText:'Run list ·'}).waitFor();
  const emitted=performance.now();
  writeFileSync(gate,'finish');
  await reader.waitForFunction(()=>document.querySelector('.terminal pre')?.textContent.endsWith('✓LAST\n'));
  const displayedMs=Math.round(performance.now()-emitted);
  const visible=await consoleText.textContent();
  assert.ok([499999,500000].includes(visible.length)); // A leading partial surrogate pair is dropped.
  assert.ok(visible.isWellFormed() && !visible.includes('�') && visible.endsWith('✓LAST\n'));
  await until(()=>consoleText.evaluate(el=>el.scrollHeight-el.scrollTop-el.clientHeight<32),3000);
  await reader.locator('.detail .succeeded').waitFor();
  await reader.locator('nav a').first().waitFor();
  assert.equal(peak,1);
  const traffic=await reader.evaluate(()=>{
    const measures={};
    for(const entry of performance.getEntriesByType('resource')){
      const url=new URL(entry.name);
      const group=url.pathname.endsWith('/log')?'logs':url.pathname==='/api/v1/runs'?'lists':'other';
      const totals=measures[group]??={requests:0,encodedBodyBytes:0,transferBytes:0};
      totals.requests++;
      totals.encodedBodyBytes+=entry.encodedBodySize;
      totals.transferBytes+=entry.transferSize;
    }
    return measures;
  });
  console.log('RUNS_BROWSER',JSON.stringify({chrome:browser.version(),displayedMs,peak,traffic}));
  assert.ok(traffic.lists.encodedBodyBytes>0 && traffic.logs.encodedBodyBytes>=1000000);
  const open=id=>reader.locator('nav a[href="/runs/'+id+'"]').click();
  const card=reader.getByTestId('artifact').filter({hasText:'build.txt'});
  const checkFile=async(id,value)=>{
    await open(id);
    const info=cli('artifacts',id).find(f=>f.path==='build.txt');
    await card.filter({hasText:info.attempt_id}).waitFor();
    assert.ok((await card.innerText()).includes(info.sha256));
    const event=reader.waitForEvent('download');
    await btn(card,'Download file').click();
    const file=await event;
    assert.equal(file.suggestedFilename(),'build.txt');
    const data=readFileSync(await file.path());
    assert.equal(data.toString(),value);
    assert.equal(createHash('sha256').update(data).digest('hex'),info.sha256);
    await card.getByText(/Browser verified/).waitFor();
    return info;
  };
  await checkFile(old,'first');
  const info=await checkFile(repeat,'second');
  const dump=reader.getByTestId('artifact').filter({hasText:'crash.dmp'});
  await dump.getByText(/may contain secrets/).waitFor();
  reader.once('dialog',d=>d.dismiss());
  await btn(dump,'Download file').click();
  const transfer=Promise.withResolvers();
  await reader.route('**/artifact?path=build.txt',async route=>{await transfer.promise;await route.abort()});
  await btn(card,'Download file').click();
  await btn(card,'Cancel download').click();
  await card.getByText('Download cancelled.').waitFor();
  transfer.resolve();
  await reader.unroute('**/artifact?path=build.txt');
  unlinkSync(join(serverDir,'artifacts',info.sha256));
  await btn(card,'Download file').click();
  await card.getByRole('alert').waitFor();
  assert.equal(await card.getByText(/Browser verified/).count(),0);
  // Model an oversized attachment without allocating or transferring 129 MiB.
  await reader.route('**/runs/'+old+'/artifacts',async route=>{
    const response=await route.fetch();
    const files=await response.json();
    await route.fulfill({response,json:files.map(f=>({...f,size:129*1024*1024}))});
  });
  await open(old);
  await card.getByText(/Over 128 MiB/).waitFor();
  assert.equal(await btn(card,'Download file').count(),0);
  assert.ok((await card.innerText()).includes(old));
  await reader.close();

  await h.stop(agent);
  const direct=cli('run','--',process.execPath,'--version').run_id;
  const op=await login('operator',direct);
  await op.locator('.detail .queued').waitFor();
  await btn(op,'+ New run').click();
  assert.deepEqual(await op.locator('#project option').allTextContents(),['demo']);
  assert.equal(await btn(op,'Cancel run').count(),0);
  await btn(op,'Start pipeline').click();
  await btn(op,'Cancel run').click();
  await op.locator('.detail .cancelled').waitFor();
  await op.getByText(/Three submissions/).waitFor();
  assert.equal(await btn(op,'Retry pipeline').count(),0);
  await op.close();
  const publisher=await login('publisher',direct);
  await btn(publisher,'+ New run').click();
  await publisher.locator('#project').selectOption('release');
  publisher.once('dialog',dialog=>dialog.dismiss());
  await btn(publisher,'Start pipeline').click();
  assert.equal(await publisher.locator('#project').count(),1);
  publisher.once('dialog',dialog=>dialog.accept());
  await btn(publisher,'Start pipeline').click();
  await btn(publisher,'Cancel run').click();
  await publisher.locator('.detail .cancelled').waitFor();
  publisher.once('dialog',dialog=>dialog.accept());
  await btn(publisher,'Retry pipeline · Publishes').click();
  await publisher.locator('.detail .queued').waitFor();
  await publisher.close();
  const admin=await login('admin',direct);
  await btn(admin,'Cancel run').click();
  await admin.locator('.detail .cancelled').waitFor();
  await btn(admin,'Sign out').click();
  await admin.locator('#token').waitFor();
  await admin.close();
  assert.deepEqual(errors,[]);
  console.log('Browser downloads, dump warning, cancellation, removed file, role matrix and sign out passed');
} finally {try { await browser?.close() } finally { await h.cleanup() }}
