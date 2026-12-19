// Runs in the M5 harness. SteamCMD is always the offline test double.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {checkRecovery} from './deployment-recovery.mjs';
import {checkExternal} from './m7-delivery.mjs';
import {mkdirSync,readFileSync,renameSync,unlinkSync,writeFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {join} from 'node:path';

function controls({h,save}){
  const deploy=(...args)=>h.cli('--role','publisher','deploy',...args);
  const read=(op='status')=>h.cli('--role','reader','deploy',op,'tide');
  const once=()=>deploy('once','tide','--confirm');
  const approve=(...ids)=>{
    const s=read();
    return deploy('approve','tide',s.assignment,'--sha256',s.sha256,'--revision',s.revision,
      ...ids.flatMap(id=>{
        const previous=s.targets.find(s=>s.target.id===id).operation;
        return previous ? ['--target',id,'--expected',id+'='+previous] : ['--target',id];
      }),'--confirm');
  };
  async function enable(server,targets){
    save('deploy.json',{version:1,targets});
    const catalog=h.cli('deploy','export');
    assert.doesNotMatch(JSON.stringify(catalog),/offline_builder|offline.exe|steamcmd|directory|private provider/);
    save('destinations.json',catalog);
    await h.stop(server);
    return h.startServer();
  }
  return {deploy,read,once,approve,enable};
}

export async function checkMigration(ctx,server,row,stage){
  const {h,calls,steam}=ctx;
  const {read,enable,approve,once,deploy}=controls(ctx);
  const before=calls(), file=join(h.serverDir,'steam-ledger.json');
  const original=readFileSync(file);
  server=await enable(server,[{id:'legacy',label:'Old Steam',project:'tide',adapter:{provider:'steam',legacy:true}}]);
  assert.throws(()=>steam('once','--confirm'),/multi-target|pending/);
  if(stage==='reconciled'){
    // A previous client already reconciled its ledger during the maintenance window.
    deploy('reconcile','tide','legacy',row.id,'--operation',read().targets[0].operation,'--remote-id','873','--confirm');
    once();
  }else{
    approve('legacy');
    if(stage==='pending') assert.throws(once,/review/);
    else once();
  }
  assert.equal(read().targets[0].status,stage);
  assert.equal(calls(),before);
  assert.deepEqual(readFileSync(file),original);
  if(stage==='verified') assert.deepEqual(readFileSync(join(h.serverDir,'steam-ledger.before-deploy.json')),original);
  unlinkSync(join(h.serverDir,'deploy.json'));
  assert.throws(()=>steam('once','--confirm'),/explicit target approval|pending/);
  unlinkSync(join(h.serverDir,'destinations.json'));
  await h.stop(server);
  return h.startServer();
}

async function browserCheck({h,token},role,clearQA){
  const {chromium}=createRequire(import.meta.url)('playwright-core');
  const browser=await chromium.launch({executablePath:process.env.SMELTER_CHROME});
  try{
    const page=await browser.newPage({ignoreHTTPSErrors:true,viewport:{width:430,height:900}});
    page.setDefaultTimeout(10000);
    await page.goto(h.serverUrl);
    await page.locator('#token').fill(token(role));
    await page.locator('#token').press('Enter');
    await page.getByText('Channels',{exact:true}).click();
    const area=page.getByRole('region',{name:'Deployment targets'});
    await area.getByText('Studio Steam').waitFor();
    if(clearQA){
      await area.getByRole('checkbox').first().check();
      await area.getByText('Review deployment').click();
      await area.getByText('Confirm deployment').waitFor();
      await clearQA();
      await area.getByText('Assign a verified build to QA first.').waitFor();
      assert.equal(await area.getByText('Confirm deployment').count(),0);
    }else if(role==='reader'||role==='operator'){
      await area.getByText('pending',{exact:true}).waitFor();
      assert.equal(await area.getByRole('checkbox').count(),0);
      assert.equal(await area.getByText('verified',{exact:false}).count(),2);
      await area.getByText('Reconciliation required').waitFor();
      await page.getByText('Deployment history',{exact:true}).click();
      await page.getByLabel('Target ID',{exact:true}).fill('studio');
      await page.getByRole('button',{name:'Apply',exact:true}).click();
      await page.locator('article').filter({hasText:'pending uncertain'}).first().waitFor();
      assert.equal(await page.locator('article').filter({hasText:'mirror'}).count(),0);
      assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth),false);
    }else{
      const second=await browser.newPage({ignoreHTTPSErrors:true});
      second.setDefaultTimeout(15000);
      await second.goto(h.serverUrl);
      await second.locator('#token').fill(token(role));
      await second.locator('#token').press('Enter');
      await second.getByText('Channels',{exact:true}).click();
      const other=second.getByRole('region',{name:'Deployment targets'});
      await other.getByRole('checkbox').first().check();
      await other.getByText('Review deployment').click();
      for(const check of await area.getByRole('checkbox').all()) await check.check();
      await area.getByText('Review deployment').click();
      assert.equal(await area.locator('li').count(),3);
      await area.getByText('Confirm deployment').click();
      await area.getByText('queued',{exact:true}).first().waitFor();
      await other.getByText('Targets changed. Cancel and review again.').waitFor();
      assert.equal(await other.getByText('Confirm deployment').isDisabled(),true);
    }
  }finally{await browser.close()}
}

export async function checkTargets(ctx,server,back,build){
  const {h,post,change,save,calls,config,digest}=ctx;
  const {serverDir,dir}=h;
  const {deploy,read,once,approve,enable}=controls(ctx);
  const profile=join(serverDir,'targets','studio');
  mkdirSync(profile,{recursive:true});
  save('targets/studio/steam.json',config);
  writeFileSync(join(profile,'steam-user.token'),'offline_builder',{mode:0o600});
  const folders=['office','mirror'].map(id=>{
    const directory=join(dir,id);
    mkdirSync(directory);
    return {project:'tide',id,label:'QA '+id,adapter:{provider:'folder',directory}};
  });
  const targets=[{project:'tide',id:'studio',label:'Studio Steam',adapter:{provider:'steam'}},...folders];
  save('deploy.json',{version:2,targets});
  assert.throws(()=>h.cli('deploy','export'),/unsupported/);
  save('deploy.json',{version:1,targets:[...targets,{...folders[0],id:'alias'}]});
  assert.throws(()=>h.cli('deploy','export'),/duplicate/);
  server=await enable(server,targets);
  const ids=targets.map(t=>t.id);
  const grant={action:'approve',project:'tide',assignment:back.id,sha256:back.sha256,
    targets:ids,revision:read().revision,confirm:true,request_id:randomUUID(),
    expected:Object.fromEntries(ids.map(id=>[id,null]))};
  const submit=(body,status,role='publisher')=>post(role,body,status,'deployments');
  await submit(grant,422); // Folder restore is unsupported. No partial approval.
  const row=await post('publisher',change(back.id,{action:'assign',...build}));
  await submit(grant,409);
  const current={...grant,assignment:row.id,sha256:row.sha256};
  for(const role of ['reader','operator']) await submit(current,403,role);
  await submit({...current,confirm:false},403);
  await submit({...current,request_id:undefined,expected:undefined},422);
  await submit({...current,targets:['studio','unknown'],expected:{studio:null,unknown:null}},409);
  await submit({...current,targets:['office','office']},422);
  await submit({...current,revision:'old'},409);
  await submit({...current,sha256:back.sha256},409);
  assert.ok(read().targets.every(s=>s.status==='idle'));
  assert.equal(deploy('preview','tide').results.length,3);
  assert.throws(()=>deploy('once','tide'),/confirm/);
  once();
  assert.equal(calls(),2);
  if(process.env.SMELTER_DEPLOY_BROWSER) await browserCheck(ctx,'publisher');
  else {
    const original=await submit(current,200);
    assert.deepEqual(await submit(current,200),original);
    await submit({...current,revision:'changed'},409);
  }
  current.request_id=randomUUID();
  await submit(current,409);
  assert.throws(once,/require review/); // simulated Steam disconnect
  const states=()=>read().targets.map(s=>s.status);
  assert.deepEqual(states(),['pending','verified','verified']);
  if(process.env.SMELTER_DEPLOY_BROWSER){
    await browserCheck(ctx,'reader');
    await browserCheck(ctx,'operator');
  }
  await h.stop(server);
  server=await h.startServer();
  assert.throws(once,/review/);
  assert.equal(calls(),3);
  assert.deepEqual(states(),['pending','verified','verified']);
  const checkFiles=()=>folders.forEach(t=>assert.equal(digest(join(t.adapter.directory,row.id)),build.sha256));
  checkFiles();
  const interrupted=read().targets[0];
  assert.equal(interrupted.reason,'transport_unknown');
  assert.equal(interrupted.phase,'uncertain');
  const absent=(op)=>deploy('reconcile','tide','studio',row.id,'--operation',op,'--not-published','--confirm');
  assert.throws(()=>absent(randomUUID()),/pending/);
  absent(interrupted.operation);
  await submit(current,409);
  const retry={...current,request_id:randomUUID(),targets:['studio'],expected:{studio:interrupted.operation}};
  const response=await submit(retry,200);
  // Missing credentials: no provider call, safe failure and no blind retry.
  unlinkSync(join(profile,'steam-user.token'));
  assert.throws(once,/review/);
  const failed=read().targets[0];
  assert.equal(failed.status,'failed');
  assert.equal(failed.reason,'steam_configuration');
  assert.deepEqual(await submit(retry,200),response);
  assert.equal(read().targets[0].status,'failed');
  await submit({...retry,request_id:randomUUID()},409);
  assert.throws(()=>deploy('approve','tide',row.id,'--target','studio','--revision',retry.revision,
    '--sha256',row.sha256,'--confirm'),/409/);
  writeFileSync(join(profile,'steam-user.token'),'offline_builder',{mode:0o600});
  approve('studio');
  assert.equal(calls(),3);
  unlinkSync(join(dir,'disconnect'));
  renameSync(join(dir,'installed'),join(dir,'old-install'));
  once();
  assert.deepEqual(states(),['uploaded','verified','verified']);
  const receipt=read().targets[0];
  once();
  assert.equal(calls(),4);
  await post('publisher',change(row.id,{action:'clear'}));
  checkFiles();
  assert.equal(read().assignment,null);
  const verify=op=>deploy('verify','tide','studio',row.id,join(dir,'installed'),'--operation',op);
  assert.throws(()=>verify(interrupted.operation),/expected an upload/);
  verify(receipt.operation);
  assert.equal(read().targets[0].status,'idle');
  verify(receipt.operation);
  const events=read('history').filter(e=>e.assignment===row.id);
  assert.doesNotMatch(JSON.stringify(events),/offline_builder|private provider|steamcmd|directory/);
  assert.ok(events.every(e=>e.attempt_id===row.attempt_id && e.run_id===build.run_id && e.sha256===build.sha256));
  for(const t of folders) assert.deepEqual(events.filter(e=>e.target===t.id).map(e=>e.status),['verified','pending','pending','queued']);
  assert.deepEqual(events.filter(e=>e.operation===receipt.operation).map(e=>e.status),
    ['verified','uploaded','pending','pending','queued']);
  assert.deepEqual(events.filter(e=>e.operation===interrupted.operation).map(e=>e.phase),
    ['reconciled','uncertain','sending','preparing',null]);
  const next=await post('publisher',change(null,{action:'assign',...build}));
  approve('office','mirror');
  server=await enable(server,targets.map(t=>({...t,label:t.label+' v2'})));
  assert.deepEqual(states(),['idle','expired','expired']);
  assert.throws(once,/review/);
  server=await enable(server,targets);
  assert.deepEqual(states(),['idle','expired','expired']);
  assert.throws(once,/review/);
  approve('office','mirror');
  const office=folders[0].adapter.directory;
  renameSync(office,office+'-offline');
  assert.throws(once,/review/);
  assert.deepEqual(states(),['idle','queued','verified']);
  renameSync(office+'-offline',office);
  const claim={...current,action:'claim',assignment:next.id,targets:['office'],revision:read().revision,
    operation:read().targets[1].operation};
  await submit(claim,422);
  claim.delivery_version=2;
  // Distinct HTTP clients race without the process-local publisher lock.
  const race=await Promise.allSettled([submit(claim,200),submit(claim,200)]);
  assert.equal(race.filter(r=>r.status==='fulfilled').length,1);
  assert.match(race.find(r=>r.status==='rejected').reason.message,/409/);
  assert.throws(once,/review/);
  assert.equal(read().targets[1].phase,'preparing');
  await submit({...claim,action:'start_effect'},200);
  await submit({...claim,action:'heartbeat'},200);
  assert.ok(read().targets[1].last_seen);
  // Simulate process loss after creating the file, before acknowledging it.
  writeFileSync(join(office,next.id),readFileSync(join(office,row.id)),{flag:'wx'});
  const clearQA=()=>post('publisher',change(next.id,{action:'clear'}));
  if(process.env.SMELTER_DEPLOY_BROWSER) await browserCheck(ctx,'publisher',clearQA);
  else await clearQA();
  assert.equal(read().targets[1].status,'pending');
  assert.throws(()=>deploy('reconcile','tide','office',next.id,'--operation',claim.operation,'--not-published','--confirm'),/exists/);
  deploy('reconcile','tide','office',next.id,'--operation',claim.operation,'--remote-id',next.id,'--confirm');
  assert.equal(read('history')[0].status,'verified');
  assert.equal(calls(),4);
  server=await checkExternal(ctx,server,build,targets,controls(ctx));
  await checkRecovery(ctx,server,build);
  console.log('Deployment targets passed: migration, independent delivery, recovery, verification, audit');
}
