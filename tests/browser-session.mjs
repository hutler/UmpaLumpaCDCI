// Same headless browser and --bin-dir setup as browser-stabilization.mjs.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {join} from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';
import {setup,until} from './harness.mjs';

const {chromium}=createRequire(import.meta.url)('playwright-core');
const h=await setup();
const {cli,serverDir,serverUrl}=h;
let browser;
try {
  const server=await h.startServer();
  const agent=h.startAgent();
  const id=cli('run','--',process.execPath,'-e','console.log("reader-output")').run_id;
  await until(()=>cli('status',id).status==='succeeded');
  await h.stop(agent);

  browser=await chromium.launch({executablePath:process.env.SMELTER_CHROME,headless:true});
  const page=await browser.newPage({ignoreHTTPSErrors:true});
  page.setDefaultTimeout(15000);
  const errors=[];
  let requests=0;
  page.on('pageerror',error=>errors.push(error.message));
  page.on('request',req=>{if(req.url().includes('/api/v1/')) requests++});
  const token=page.locator('#token');
  const output=page.locator('pre').filter({hasText:'reader-output'});
  const button=name=>page.getByRole('button',{name,exact:true});
  async function login(role) {
    await token.fill(readFileSync(join(serverDir,role+'.token'),'utf8').trim());
    await token.press('Enter');
    await page.locator('.tabs small').filter({hasText:role}).waitFor();
  }
  async function expired() {
    await page.getByRole('alert').filter({hasText:'Token invalid or expired'}).waitFor();
    assert.equal(await token.inputValue(),'');
    assert.equal(new URL(page.url()).pathname,'/');
    assert.equal(await page.locator('pre, nav, #command, .tabs, .notices').count(),0);
    assert.doesNotMatch(await page.locator('body').textContent(),/reader-output|admin-only/);
    const stopped=requests;
    await delay(2400);
    assert.equal(requests,stopped,'polls continued after logout');
  }
  await page.goto(serverUrl+'/runs/'+id+'?offset=0');
  await login('reader');
  await page.locator('#evidence pre').filter({hasText:'reader-output'}).waitFor();
  await page.locator('pre:not(#evidence pre)').filter({hasText:'reader-output'}).waitFor();
  // Real restart and credential rotation. The next poll invalidates the UI.
  await h.stop(server);
  cli('rotate-tokens','--confirm');
  await h.startServer();
  await expired();

  let reads=0,writes=0;
  await page.route('**/api/v1/runs?**',route=>{
    if (++reads===1) return route.abort();
    if (reads===2) return route.fulfill({status:503});
    return route.continue();
  });
  await page.route('**/api/v1/runs',route=>{
    writes++;
    return route.fulfill({status:503});
  });
  await login('admin');
  await button('+ New run').click();
  await page.locator('#command').fill('["admin-only"]');
  await button('Queue run').click();
  await page.getByRole('alert').filter({hasText:'Server error'}).first().waitFor();
  await output.waitFor();
  assert.ok(reads>=3);
  assert.equal(writes,1);
  // Keep the terminal attempt live for one more log read. Deny only its log,
  // then the whole run, leaving the rest of the session live.
  const status='**/api/v1/runs/'+id;
  const logs='**/api/v1/runs/*/log?**';
  const running={...cli('status',id),status:'running'};
  let denyLog=false,denyRun=false;
  await page.route(status,route=>route.fulfill(denyRun?{status:403}:{json:running}));
  await page.route(logs,route=>denyLog?route.fulfill({status:403}):route.continue());
  const link=page.locator('nav a[href="/runs/'+id+'"]');
  await link.click();
  await page.locator('.detail .running').waitFor();
  await output.waitFor();
  denyLog=true;
  await page.getByRole('alert').filter({hasText:'Log · Your role'}).waitFor();
  assert.equal(await output.count(),0);
  assert.equal(await link.count(),1);
  denyRun=true;
  await page.getByRole('alert').filter({hasText:'Run status · Your role'}).waitFor();
  await delay(2200);
  assert.equal(await output.count(),0);
  assert.equal(await link.count(),0);
  assert.equal(await page.locator('#command').inputValue(),'["admin-only"]');
  await page.unroute(status);
  await page.unroute(logs);

  // Force a late 401 which ignores AbortSignal. It must not expire a later login.
  await page.evaluate(()=>{
    const send=window.fetch;
    window.fetch=(url,options)=>{
      if (String(url).startsWith('/api/v1/runs?')) {
        window.fetch=send;
        return new Promise(resolve=>window.releaseOld=()=>resolve(new Response('',{status:401})));
      }
      return send(url,options);
    };
  });
  await page.waitForFunction(()=>!!window.releaseOld);
  await button('Sign out').click();
  await login('reader');
  await output.waitFor();
  await page.evaluate(()=>window.releaseOld());
  await delay(250);
  assert.equal(await output.count(),1);
  assert.equal(await button('+ New run').count(),0);
  await button('Alerts').click();
  assert.equal(await page.locator('.notices button').count(),0);
  await page.route(logs,route=>route.fulfill({status:401}));
  await link.click();
  await expired();
  await page.unroute(logs);
  await login('admin');
  await button('+ New run').click();
  assert.equal(await page.locator('#command').inputValue(),'');
  assert.equal(writes,1);
  assert.deepEqual(errors,[]);
  console.log('Chrome',browser.version(),'token rotation, roles, 401/403, late response, read recovery and single POST passed');
} finally {
  try { await browser?.close(); } finally { await h.cleanup(); }
}
