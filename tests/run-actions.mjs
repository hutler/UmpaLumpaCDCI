// Match every offered action to the mutation on a real loopback server.
// Publication is a policy flag only. A local agent runs one report job.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {readFileSync,renameSync,writeFileSync} from 'node:fs';
import {request} from 'node:https';
import {join} from 'node:path';
import {setup,until} from './harness.mjs';

const h=await setup();
try {
  const {serverDir,serverUrl}=h;
  const save=(file,data)=>writeFileSync(join(serverDir,file),JSON.stringify(data));
  const command=[process.execPath,'--version'];
  const roles=['reader','operator','publisher','admin'];
  const projects=['normal','release','budget','reports'].map(name=>({name,file:name+'.yml',publish:name==='release'}));
  save('projects.json',{projects});
  for (const {file,publish} of projects) save(file,{version:1,jobs:{demo:{command,publish}}});
  const pkg=JSON.parse(execFileSync(process.execPath,['sdk/package.mjs','report','example.report',
    '1.0.0','sdk/examples/report.js',join(h.dir,'report')]));
  const pin=h.cli('extension','install','--manifest',pkg.manifest,'--module',pkg.module,
    '--sha256',pkg.sha256,'--confirm').identity;
  save('reports.yml',{version:1,jobs:{demo:{
    command:[process.execPath,'-e',`require('fs').writeFileSync('report.txt','{"passed":1,"failed":0,"skipped":0}')`],
    artifacts:['report.txt'],report:{extension:pin.id,artifact:'report.txt'}
  }}});
  await h.startServer();
  const ca=readFileSync(join(serverDir,'cert.pem'));
  const api=(role,path,expected=200,body)=>new Promise((resolve,reject)=>{
    const token=role ? readFileSync(join(serverDir,role+'.token'),'utf8').trim() : 'invalid';
    const req=request(serverUrl+'/api/v1/'+path,{ca,method:body?'POST':'GET',
      headers:{authorization:'Bearer '+token,'Content-Type':'application/json'}},res=>{
      let text='';
      res.setEncoding('utf8');
      res.on('data',s=>text+=s);
      res.on('end',()=>{
        try {
          assert.equal(res.statusCode,expected,role+' '+path+' '+text);
          resolve(expected===200?JSON.parse(text):text);
        } catch(e) { reject(e); }
      });
    });
    req.on('error',reject).end(body?JSON.stringify(body):undefined);
  });
  const post=(role,path,expected=200)=>api(role,path,expected,{});
  const options=(role,id)=>api(role,'runs/'+id+'/actions');
  const cancel=(role,id,code)=>post(role,'runs/'+id+'/cancel',code);
  const retry=(role,id,code=200,confirm=false)=>post(role,'pipelines/'+id+'/retry'+(confirm?'?confirm_publish=true':''),code);
  const start=(role,name,code=200,confirm=false)=>post(role,'projects/'+name+'/start'+(confirm?'?confirm_publish=true':''),code);
  await api(null,'access',401);
  const agent=h.startAgent();
  const first=await start('operator','reports');
  const report=first.runs[0].run_id;
  await until(async()=> (await api('reader','runs/'+report)).status==='succeeded');
  await h.stop(agent);
  const before=await api('reader','runs');
  assert.ok((await options('operator',report)).retry);
  // Disable between hint and submission. No new run or spent retry.
  h.cli('extension','disable',pin.id,'--confirm');
  assert.match(await retry('operator',first.pipeline_id,409),/pinned extension unavailable/);
  for (const role of roles) {
    const expected={cancel:false,retry:false,publish:false,limited:false};
    if(role!=='reader') expected.unavailable_pin=pin;
    assert.deepEqual(await options(role,report),expected);
    await retry(role,first.pipeline_id,role==='reader'?403:409);
  }
  h.cli('extension','enable',pin.id,'--confirm');
  const registry=join(serverDir,'extensions.json');
  renameSync(registry,registry+'.off');
  assert.deepEqual((await options('operator',report)).unavailable_pin,pin);
  await retry('operator',first.pipeline_id,409);
  renameSync(registry+'.off',registry);
  assert.deepEqual(await api('reader','runs'),before);
  // An offline agent is a queue issue, not a missing server pin.
  for (const role of ['operator','publisher']) {
    assert.ok((await options(role,report)).retry);
    const again=await retry(role,first.pipeline_id);
    await cancel(role,again.runs[0].run_id);
  }
  assert.ok((await options('operator',report)).limited);
  await retry('operator',first.pipeline_id,429);
  for(const role of roles) {
    const admin=role==='admin', publisher=admin || role==='publisher', writer=role!=='reader';
    if (!admin) await api(role,'runs',403,{command});
    const direct=await api('admin','runs',200,{command});
    assert.deepEqual(await options(role,direct.run_id),{cancel:admin,retry:false,publish:false,limited:false});
    await cancel(role,direct.run_id,admin?200:403);
    if(!admin) await cancel('admin',direct.run_id);

    for(const [name,allowed,publish] of [['normal',writer,false],['release',publisher,true]]) {
      save(name+'.yml',{version:1,jobs:{demo:{command:[...command,role],publish}}});
      if(!allowed) await start(role,name,403,true);
      if(allowed && publish) await start(role,name,409);
      const p=await start(allowed?role:'admin',name,200,publish);
      const id=p.runs[0].run_id;
      const path='runs/'+id+'/actions';
      await api(null,path,401);
      assert.equal((await options(role,id)).cancel,allowed);
      await retry(role,p.pipeline_id,allowed?409:403,true);
      await cancel(role,id,allowed?200:403);
      if(!allowed) await cancel('admin',id);
      const actions=await options(role,id);
      assert.equal(actions.cancel,false);
      assert.equal(actions.retry,allowed);
      if(allowed) {
        assert.equal(actions.publish,publish);
        if(publish) await retry(role,p.pipeline_id,409);
        const again=await retry(role,p.pipeline_id,200,publish);
        await cancel(role,again.runs[0].run_id);
      } else {
        await retry(role,p.pipeline_id,403,true);
      }
    }
  }
  const p=await start('operator','budget');
  const id=p.runs[0].run_id;
  await cancel('publisher',id);
  await start('publisher','budget');
  await start('operator','budget');
  for(const role of ['operator','publisher']){
    const a=await options(role,id);
    assert.ok(a.limited && !a.retry);
    await start(role,'budget',429);
    await retry(role,p.pipeline_id,429);
  }
  assert.ok((await options('admin',id)).retry);
  for(let i=0;i<2;i++) await retry('admin',p.pipeline_id);
  assert.ok((await options('admin',id)).limited);
  await retry('admin',p.pipeline_id,429);
  console.log('Four roles, direct commands, registered starts, publication confirmation, cancel, retry and both limits passed');
} finally { await h.cleanup(); }
