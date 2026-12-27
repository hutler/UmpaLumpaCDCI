import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';
import {resolve} from 'node:path';
import {navigation} from '../scripts/m10-navigation.mjs';
import {peerPortal} from '../scripts/m10-peer.mjs';
import {portal} from '../scripts/m10-portal.mjs';
import {lodePeer} from './m10-lode.mjs';
import {shnirPeer} from './m10-shnir.mjs';

function routing(binding,build,shnir,lode) {
  const profile=JSON.parse(readFileSync(new URL('../docs/integrations/m10-suite.json',import.meta.url)));
  profile.issuer=binding.issuer;
  const clients=[binding,shnir.site,lode.site];
  for(const [i,row] of profile.installations.entries()) {
    const client=clients[i];
    assert.equal(row.installation_id,client.installation);
    row.client_id=client.clientId;
    row.origin=new URL(client.redirectUri).origin;
  }
  profile.installations[2].projects[0].depot_id=lode.ref.depot_id;
  const config={profile,links:[{build,source:lode.ref}]};
  const routes=navigation(config,binding);
  for(const [i,patch] of [[0,{installation_id:'smelter-b'}],[1,{product_version:'1.0.0-rc.1'}],
    [2,{adapter_version:'1.0'}],[2,{capabilities:[]}],[1,{client_id:binding.clientId}],
    [2,{origin:'https://example.org/?token=fake'}]]) {
    const other=structuredClone(config);
    Object.assign(other.profile.installations[i],patch);
    assert.throws(()=>navigation(other,binding));
  }
  assert.throws(()=>routes.buildURL({...build,token:'fake'}));
  assert.equal(routes.sourceURL({...build,attempt_id:build.pipeline_id}),undefined);
  assert.throws(()=>routes.sourcePath({...lode.ref,revision:3}));
  return routes;
}

export async function jointCheck(context) {
  const {site,artists,accounts,lab,tls,binding,built}=context;
  const build={schema_version:1,installation_id:site.installation,project_id:'tide',local_project:'tide',
    pipeline_id:built.pipeline,run_id:built.run,attempt_id:built.attempt};
  const resources=[];
  const keep=obj=>{resources.unshift(obj);return obj;};
  try {
    console.log('M10 joint: enrollment');
    const shnir=keep(await shnirPeer({...context,build}));
    const lode=keep(await lodePeer(context));
    const routes=routing(binding,build,shnir,lode);
    for(const peer of [shnir,lode]) {
      assert.ok(peer.site.subject===artists.a.id && peer.site.issuer===lab.base);
      await peer.grant();
      await peer.checkPins(await peer.site.login());
    }
    const a=await shnir.site.login(),b=await lode.site.login();
    assert.ok(a.claims.sub===b.claims.sub && a.accessToken!==b.accessToken);
    await assert.rejects(shnir.reader(b));
    await assert.rejects(lode.reader(a));
    for(const peer of [shnir,lode]) {
      await assert.rejects(peer.reader(await peer.site.login(artists.b)));
    }
    const web={routes,key:tls('key'),cert:tls('cert')};
    const card=keep(await peerPortal({...shnir,...web}));
    const source=keep(await peerPortal({...lode,...web}));
    keep(await portal({...web,site,accounts,redirectUri:binding.redirectUri}));
    await site.sync();
    const {chromium}=await import(pathToFileURL(resolve(process.env.SMELTER_PLAYWRIGHT,'index.mjs')));
    const browser=keep(await chromium.launch({executablePath:process.env.SMELTER_CHROME,headless:true}));
    const ctx=await browser.newContext({ignoreHTTPSErrors:true});
    ctx.setDefaultTimeout(16000);
    async function signIn(who) {
      const [name,value]=who.client.cookie.split('=');
      await ctx.addCookies([{name,value,url:lab.base+'/',secure:true,httpOnly:true,sameSite:'Lax'}]);
    }
    await signIn(artists.a);
    const open=async url=>{
      const page=await ctx.newPage();
      await page.goto(url);
      return page;
    };
    console.log('M10 joint: Shnir browser');
    const issue=await open(card.url);
    assert.equal(await issue.evaluate(async()=> (await fetch('/backchannel',{method:'POST',
      headers:{'Content-Type':'application/x-www-form-urlencoded'},body:'logout_token=invalid'})).status),403);
    const link=await issue.locator('a').getAttribute('href');
    const expected=new URL(routes.buildURL(build));
    assert.ok(link.startsWith(expected.origin+'/#build='));
    assert.deepEqual(JSON.parse(decodeURIComponent(new URL(link).hash.slice(7))),build);
    const page=await open(link);
    await page.locator('a[href="/login"]').click();
    const exact=async()=>{
      await page.locator('aside a').waitFor();
      const result=JSON.parse(await page.locator('pre').textContent());
      for(const field of Object.keys(build)) assert.equal(result[field],build[field]);
      assert.equal(result.status,'succeeded');
      assert.equal(await page.locator('aside a').getAttribute('href'),source.url);
    };
    await exact();
    assert.equal(await page.locator('#role').textContent(),'managed · Оператор');
    const revision=await open(source.url);
    await revision.locator('pre').waitFor();
    assert.equal(await revision.locator('pre').textContent(),'Environment\n');
    assert.ok((await revision.locator('main').textContent()).includes(lode.ref.path+' · r2'));
    const cookies=await ctx.cookies();
    const local=cookies.filter(c=>['__Host-smelter','__Host-shnir','__Host-lode'].includes(c.name));
    assert.ok(local.length===3 && new Set(local.map(c=>c.domain)).size===3 &&
      new Set(local.map(c=>c.value)).size===3 && local.every(c=>c.secure && c.httpOnly));
    for(const tab of [page,issue,revision]) {
      assert.ok(!new URL(tab.url()).search && !new URL(tab.url()).hash);
      assert.ok(await tab.evaluate(()=>!document.cookie && !localStorage.length && !sessionStorage.length));
    }
    console.log('M10 joint: one PSina account, three separate browser clients, exact attempt and r2 at HEAD r3');
    const denied=async tab=>{
      await tab.locator('main[hidden]').waitFor({state:'attached'});
      assert.equal(await tab.locator('main').textContent(),'');
    };
    await shnir.revoke({offline:true});
    await denied(issue);
    assert.equal(await revision.evaluate(async()=> (await fetch('/preview')).status),200);
    await exact();
    await lode.revoke({offline:true});
    await denied(revision);
    for(const peer of [shnir,lode]) {
      await peer.site.sync();
      await peer.grant();
    }
    for(const tab of [issue,revision]) {
      assert.equal(await tab.evaluate(async()=> (await fetch('/preview')).status),403);
      await tab.reload();
    }
    await issue.locator('a').waitFor();
    await revision.locator('pre').waitFor();
    await exact();
    await lab.shutdown();
    try {
      await Promise.all([denied(issue),denied(revision),page.locator('main[hidden]').waitFor({state:'attached'})]);
      assert.equal(await page.locator('pre').textContent(),'');
      assert.equal(await page.locator('aside').textContent(),'');
    } finally {await lab.restart();}
    assert.ok(lab.base===binding.issuer && lab.adapterBase===binding.origin);
    await site.sync();
    await page.locator('a[href="/login"]').click();
    await page.locator('section p').first().waitFor();
    await page.locator('#refresh').click();
    await page.locator('section p').first().waitFor();
    assert.equal(await page.locator('aside a').count(),0);
    await page.locator('#logout').click();
    await page.locator('main[hidden]').waitFor({state:'attached'});
    await signIn(artists.b);
    await page.locator('a[href="/login"]').click();
    await page.locator('section p').first().waitFor();
    assert.equal(await page.locator('#role').textContent(),'managed · Читатель');
    assert.equal(await page.locator('select option').count(),1);
    assert.equal(await page.locator('#start:visible,#qa:visible').count(),0);
    const status=await page.evaluate(async()=>{
      const {csrf,epoch}=await (await fetch('/session')).json();
      return Promise.all([['start',{request_id:crypto.randomUUID()}],['head',{channel:'qa'}]].map(async([op,args])=>
        (await fetch('/action',{method:'POST',headers:{'Content-Type':'application/json','X-Smelter-CSRF':csrf},
          body:JSON.stringify({op,args,epoch})})).status));
    });
    assert.deepEqual(status,[403,403]);
    await page.getByText('Попытка',{exact:true}).first().click();
    await page.waitForFunction(()=>document.querySelector('pre').textContent.includes('attempt_id'));
    await context.revokeViewer();
    await page.locator('main[hidden]').waitFor({state:'attached'});
    assert.equal(await page.locator('pre').textContent(),'');
    assert.equal(await page.locator('section').textContent(),'');
    console.log('PASS M10 joint: independent revocations, viewer, denied writes, real issuer outage');
  } finally {
    for(const obj of resources) await obj.close();
  }
}
