import {join,resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {spawn,spawnSync} from 'node:child_process';
import {once} from 'node:events';
import {createInterface} from 'node:readline';
import {X509Certificate,randomUUID,createHash} from 'node:crypto';
import {readFileSync,mkdirSync,writeFileSync,chmodSync,copyFileSync} from 'node:fs';
import assert from 'node:assert/strict';
import {get} from 'node:https';
const kit=resolve(process.argv[2]),psina=resolve(process.argv[3]),cli=join(kit,'bin/smelter-lan');
process.chdir(psina);
const load=p=>import(pathToFileURL(join(psina,p)));
const {withProduct}=await load('scripts/product-lab.mjs');
const {chromium}=await load('node_modules/playwright-core/index.mjs');
const {access}=await load('scripts/access-lab.mjs');
const {peer}=await load('scripts/mtls.mjs');
await withProduct(async({lab,db,artists,owner,product})=>{
  const root=join(db.root,'persist'),input=join(db.root,'input'),tls=join(db.root,'tls');
  const origin='https://smelter.studio.test:8446',project='tide',installation='smelter',person=artists.a;
  const local_id='artist',subject=person.id,target={operation:'runs.read',object_type:'project',object_id:project};
  const admin=async(action,body={},who=owner)=>{
    const response=await who.client.post('adapter',{action,installation,...body});
    assert.equal(response.status,200,action);return response.body;
  };
  const exec=(action,args=[],data,fail=false)=>{
    const r=spawnSync(cli,[action,root,...args],{input:JSON.stringify(data),timeout:90000,encoding:'utf8'});
    if(fail){assert.ok(r.status>0);return;}
    if(r.status!==0) throw Error('CLI '+action+' status '+r.status+' '+(r.stderr.match(/"code":"[A-Z_]+"/)?.[0]??''));
    const output=JSON.parse(r.stdout);
    assert.ok(output.ok,action);return output.result??output;
  };
  exec('install');
  exec('install',[],undefined,true);
  mkdirSync(input,{mode:0o700});
  const client=lab.command('oidc-client','web',origin+'/callback',origin+'/backchannel');
  const clientId=client.client_id;
  for(const [a,b] of [['ca','server-ca'],['adapter-ca','adapter-ca'],['a-cert','adapter'],['a-key','adapter-key'],['next-cert','web'],['next-key','web-key']]){
    copyFileSync(join(tls,a+'.pem'),join(input,b+'.pem'));
    chmodSync(join(input,b+'.pem'),0o600);
  }
  writeFileSync(join(input,'client.secret'),client.client_secret,{mode:0o600});
  writeFileSync(join(input,'site.json'),JSON.stringify({installation,clientId,accounts:[{subject,local_id,
    memberships:[{project_id:project,local_project:project,rights:['runs.read'],channels:[]}]}]}),{mode:0o600});
  exec('configure',['0.0.0.0',input],undefined,true);
  const c=exec('configure',[process.env.LAN_IP,input]);
  assert.ok(c.adapter_sha256===peer(lab,'a').fingerprint);
  await admin('register',{product:'smelter',fingerprint:c.adapter_sha256,owner:product.id,
    adapter_version:'1.0',contract_version:1,capability_version:1});
  await admin('bind-client',{client_id:clientId});
  await admin('map',{project,local_project:project,targets:[{...target,local_role:'runs.read'}]});
  assert.ok(exec('check').mtls);
  console.log('PASS new signed slot, duplicate refusal, separate CA and adapter fingerprint, DNS, issuer, mTLS');
  const {id,challenge}=await admin('begin-link',{},person);
  const link={id,subject,local_id,confirmed:true};
  exec('link',[],{...link,action:'prove',challenge});
  await admin('consent',{id,local_id,accept:true},person);
  exec('link',[],{...link,action:'activate',receipt_id:randomUUID()});
  assert.equal(exec('status').ready,false);
  for(const mode of ['pilot','managed']){
    const pilot=mode==='pilot'?[local_id]:[];
    const {report_hash}=exec('inspect');
    const {inventory_id}=exec('inventory',[],{mode,pilot,report_hash,recovery_verified:true});
    await admin('mode',{inventory_id,mode,pilot,confirm:true});
    const result=exec('status');
    assert.equal(result.mode,mode);
    assert.equal(result.ready,mode==='managed');
  }
  console.log('PASS CLI link, consent, standalone to pilot to managed, reopened installation');
  const profile=randomUUID(),rules=[{...target,product:'smelter',installation_id:installation,days:2}];
  const {version}=await access(owner,'publish',{project,profile,expected:0,rules});
  const batch=await access(owner,'draft',{project,profile,version,subject,teams:[],expires:new Date(Date.now()+86400000).toISOString()});
  let [row]=batch.requests;
  for(const [actor,action] of [[owner,'submit'],[owner,'lead'],[product,'owner']])
    row=await access(actor,action,{id:row.id,expected:row.version});
  assert.ok(exec('status').ready);
  const host=spawn(cli,['serve',root],{stdio:['pipe','pipe','pipe']});
  let browser;
  try {
    const [line]=await once(createInterface({input:host.stdout}),'line',{signal:AbortSignal.timeout(30000)});
    assert.ok(JSON.parse(line).ok);
    await new Promise((ok,fail)=>get(origin,{ca:lab.ca,agent:false},res=>{res.resume();if(res.statusCode===200)ok();else fail(Error('web'));}).on('error',fail));
    const spki=['cert','next-cert'].map(s=>createHash('sha256').update(new X509Certificate(
      readFileSync(join(tls,s+'.pem'))).publicKey.export({format:'der',type:'spki'})).digest('base64')).join(',');
    browser=await chromium.launch({executablePath:process.env.CHROME,headless:true,
      args:['--ignore-certificate-errors-spki-list='+spki,'--no-proxy-server']});
    const page=await browser.newPage();
    page.setDefaultTimeout(14000);
    const [name,value]=person.client.cookie.split('=');
    await page.context().addCookies([{name,value,url:lab.base+'/',secure:true,httpOnly:true,sameSite:'Lax'}]);
    await page.goto(origin);
    await page.locator('a[href="/login"]').click();
    await page.getByText('managed · Читатель').waitFor();
    assert.equal(await page.locator('select').inputValue(),project);
    const statuses=await page.evaluate(async()=>{
      const {csrf,epoch}=await (await fetch('/session')).json();
      return Promise.all([['runs',{limit:5,offset:0}],['start',{request_id:crypto.randomUUID()}],['head',{channel:'qa'}]].map(async([op,args])=>
        (await fetch('/action',{method:'POST',headers:{'Content-Type':'application/json','X-Smelter-CSRF':csrf},
          body:JSON.stringify({op,args,epoch})})).status));
    });
    assert.deepEqual(statuses,[200,403,403]);
    const record=(await access(owner,'matrix',{project,subject})).requests.find(r=>r.id===row.id);
    await access(owner,'revoke',{id:row.id,expected:record.version});
    await page.locator('main[hidden]').waitFor({state:'attached'});
    console.log('PASS headless HTTPS :8446 through PSina :8443 + :8444, reader 200, start/QA 403, revoke closed UI');
  } finally {
    await browser?.close();
    if(host.exitCode===null){const done=once(host,'exit');host.stdin.end('{"op":"stop"}\n');await done;}
  }
  assert.ok(exec('status').ready);
  console.log('PASS stopped and verified persistent managed slot');
});
