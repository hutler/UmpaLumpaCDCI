// Exercise a separately installed publisher against a disposable server.
import assert from 'node:assert/strict';
import {execFileSync,spawn} from 'node:child_process';
import {copyFileSync,existsSync,mkdirSync,renameSync,unlinkSync,writeFileSync} from 'node:fs';
import {join,resolve,basename} from 'node:path';
import {until} from './harness.mjs';

const call=(exe,...args)=>execFileSync(exe,args,{stdio:'pipe',timeout:60000,windowsHide:true,encoding:'utf8'}).trim();

function install({dir,bin}) {
  const pkg=join(dir,'test-release'), publisher=join(dir,'publisher');
  const signer=resolve(import.meta.dirname,'../scripts/sign-release.mjs');
  const key=join(dir,'test.key');
  mkdirSync(pkg);
  for(const name of ['smelter','smelter-agent','smelter-game','smelter-setup']){
    copyFileSync(bin(name),join(pkg,basename(bin(name))));
  }
  const pub=call(process.execPath,signer,'keygen',key).split(' ').at(-1);
  call(process.execPath,signer,'sign',key,pkg);
  call(bin('smelter-setup'),'install',publisher,'--component','publisher','--key',pub,'--package',pkg);
  return {data:join(publisher,'data'),client:call(join(publisher,basename(bin('smelter-setup'))),'path',publisher)};
}

export async function checkRecovery({h,post,change,digest},server,build){
  const {dir,serverDir,serverUrl,cli}=h;
  const {data,client}=install(h);
  const credentials=()=>{
    for(const name of ['cert.pem','publisher.token'])copyFileSync(join(serverDir,name),join(data,name));
  };
  mkdirSync(data,{recursive:true});
  credentials();
  assert.ok(!existsSync(join(data,'admin.token')));
  const opts=['--data-dir',data,'--server',serverUrl,'--json','--role','publisher','deploy'];
  const pub=(...args)=>JSON.parse(call(client,...opts,...args));
  const status=()=>pub('status','tide');
  const once=()=>pub('once','tide','--confirm');
  const targets=Array.from({length:64},(_,n)=>{
    const directory=join(dir,'qa'+n);
    mkdirSync(directory);
    return {project:'tide',id:'drop'+n,label:'QA '+n,adapter:{provider:'folder',directory}};
  });
  const catalog=join(serverDir,'destinations.json');
  writeFileSync(join(data,'deploy.json'),JSON.stringify({version:1,targets}));
  const defs=pub('export');
  await h.stop(server);
  unlinkSync(join(serverDir,'deploy.json'));
  writeFileSync(catalog,JSON.stringify(defs));
  assert.equal(pub('check','--probe','--catalog',catalog).ok,true);
  server=await h.startServer();
  const row=await post('publisher',change(null,{action:'assign',...build}));
  const approve=(...ids)=>{
    const s=status();
    return pub('approve','tide',row.id,'--sha256',row.sha256,'--revision',s.revision,
      ...ids.flatMap(id=>{
        const op=s.targets.find(t=>t.target.id===id).operation;
        return op ? ['--target',id,'--expected',id+'='+op]:['--target',id];
      }),'--confirm');
  };
  const path=n=>join(targets[n].adapter.directory,row.id);
  assert.equal(pub('preview','tide').results.length,64);
  approve('drop0');
  await h.stop(server);
  server=await h.startServer();
  assert.equal(status().targets[0].status,'queued');
  await h.stop(server);
  const backup=join(dir,'backup');
  const meta=cli('backup','--out',backup);
  renameSync(serverDir,join(dir,'before-restore'));
  cli('restore','--from',backup,'--sha256',meta.sha256);
  credentials();
  server=await h.startServer();
  assert.equal(status().targets.length,0);
  await h.stop(server);
  renameSync(catalog+'.disabled',catalog);
  server=await h.startServer();
  assert.equal(status().targets[0].reason,'backup_restored');
  assert.throws(once,/review/);
  assert.ok(!existsSync(path(0)));
  // Optional comparison with the previous release, using a local folder only.
  const previous=process.env.SMELTER_PREVIOUS_BIN;
  if(previous){
    const old=(...args)=>call(previous,...opts,...args);
    const before=status();
    assert.throws(()=>old('approve','tide',row.id,'--sha256',row.sha256,'--revision',before.revision,
      '--target','drop0','--confirm'),/422|update the publisher/);
    assert.equal(JSON.parse(old('history','tide'))[0].status,'expired');
    await h.stop(server);
    server=await h.startServer(previous);
    assert.equal(JSON.parse(old('status','tide')).targets[0].status,'expired');
    assert.throws(once,/upgrade the server/);
    try{old('once','tide','--confirm')}catch(error){assert.match(error.message,/review/)}
    assert.ok(!existsSync(path(0)));
    await h.stop(server);
    server=await h.startServer();
    assert.equal(status().targets[0].operation,before.targets[0].operation);
    assert.equal(status().targets[0].status,'expired');
    console.log('Mixed-version delivery and rollback checks passed');
  }
  // A conflict must never destroy other files or allow a blind retry.
  writeFileSync(path(0),'different');
  approve('drop0');
  assert.throws(once,/review/);
  const conflict=status().targets[0];
  assert.equal(conflict.reason,'folder_conflict');
  assert.equal(conflict.phase,'uncertain');
  assert.throws(()=>approve('drop0'),/409/);
  assert.throws(()=>pub('reconcile','tide','drop0',row.id,'--operation',conflict.operation,'--not-published','--confirm'),/exists/);
  renameSync(path(0),join(dir,'conflicting-file'));
  pub('reconcile','tide','drop0',row.id,'--operation',conflict.operation,'--not-published','--confirm');

  approve(...targets.map(t=>t.id));
  const events=(...args)=>pub('history','tide','--assignment',row.id,'--limit','17',...args);
  const first=events();
  assert.equal(first.items.length,17);
  once();
  for(let n=0;n<64;n++)assert.equal(digest(path(n)),row.sha256);
  const all=()=>{
    let page=events();
    const rows=[...page.items];
    while(page.next){
      page=events('--before',String(page.next));
      rows.push(...page.items);
    }
    return rows;
  };
  const rows=all();
  assert.ok(rows.length>200);
  assert.ok(rows.every((r,i)=>r.assignment===row.id && (!i||r.seq<rows[i-1].seq)));
  assert.deepEqual(events('--before',String(first.next)).items,rows.filter(r=>r.seq<first.next).slice(0,17));
  assert.equal(pub('history','tide').length,100);
  assert.equal(events('--operation',conflict.operation,'--target','drop0').items.length,4);

  const watcher=spawn(client,[...opts,'watch','tide','--confirm','--interval-secs','10'],
    {cwd:dir,stdio:['ignore','pipe','pipe'],windowsHide:true});
  let log='';
  for(const pipe of [watcher.stdout,watcher.stderr])pipe.on('data',data=>log+=data);
  const seen=needle=>until(()=>{
    if(watcher.exitCode!==null)throw Error(log.slice(-500));
    return log.includes(needle);
  });
  try{
    await seen('"verified"');
    assert.throws(once,/publisher already running/);
    await h.stop(server);
    await seen('Retrying read-only poll');
    log='';
    server=await h.startServer();
    await seen('"verified"');
    assert.equal(all().length,rows.length);
  }finally{
    watcher.kill();
    await until(()=>watcher.exitCode!==null||watcher.signalCode!==null);
  }
  console.log('Separate publisher passed: restore revocation, conflict, 64 targets, pagination and watch recovery');
}
