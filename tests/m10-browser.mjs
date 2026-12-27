import assert from 'node:assert/strict';
import {pathToFileURL} from 'node:url';
import {resolve} from 'node:path';
import {portal} from '../scripts/m10-portal.mjs';

export async function browserCheck({site,redirectUri,accounts,tls,cookie,issuer}) {
  const {chromium}=await import(pathToFileURL(resolve(process.env.SMELTER_PLAYWRIGHT,'index.mjs')));
  const server=await portal({site,redirectUri,accounts,cert:tls('cert'),key:tls('key')});
  let browser;
  try {
    browser=await chromium.launch({executablePath:process.env.SMELTER_CHROME,headless:true});
    const page=await browser.newPage({ignoreHTTPSErrors:true});
    page.setDefaultTimeout(12000);
    // Only the disposable lab supplies the PSina-side signed-in browser cookie.
    assert.notEqual(new URL(issuer).hostname,new URL(redirectUri).hostname);
    const [name,value]=cookie.split('=');
    await page.context().addCookies([{name,value,url:issuer+'/',secure:true,httpOnly:true,sameSite:'Lax'}]);
    const origin=new URL(redirectUri).origin;
    await page.goto(origin);
    await page.locator('a').click();
    await page.locator('main:not([hidden]) section p').first().waitFor();
    assert.equal(await page.locator('select').inputValue(),'tide');
    const ref=await page.getByText('Ссылка',{exact:true}).first().getAttribute('href');
    const attempt=JSON.parse(decodeURIComponent(ref.split('=')[1])).attempt_id;
    await page.goto(origin+ref);
    await page.reload();
    await page.waitForFunction(id=>document.querySelector('pre').textContent.includes(id),attempt);
    assert.equal(await page.evaluate(async()=>document.cookie),'');
    const invalid=await page.evaluate(async()=> (await fetch('/action',{method:'POST',
      headers:{'Content-Type':'application/json','x-local-id':'artist'},body:'{}'})).status);
    assert.equal(invalid,403);
    await page.getByText('Журнал',{exact:true}).first().click();
    await page.waitForFunction(()=>document.querySelector('pre').textContent.includes('tide-'));
    await page.locator('#qa').click();
    await page.waitForFunction(()=>document.querySelector('pre').textContent.includes('sha256'));
    await page.locator('select').selectOption('other');
    await page.locator('section p').first().waitFor();
    assert.equal(await page.locator('pre').textContent(),'');
    await page.locator('#logout').click();
    await page.locator('a[href="/login"]').waitFor();
    console.log('Chrome headless: login, CSRF, log, QA, project switch, logout OK');
  } finally {await browser?.close();await server.close();}
}
