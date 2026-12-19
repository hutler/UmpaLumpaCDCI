// Read-only preflight on an initialized directory and a real SQLite/WAL server.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {once} from 'node:events';
import {mkdirSync,readFileSync,readdirSync,statSync,unlinkSync,writeFileSync} from 'node:fs';
import {createServer} from 'node:net';
import {join} from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {setup} from './harness.mjs';

const h=await setup();
const {bin,dir,serverDir,serverUrl}=h;
const listen=new URL(serverUrl).host;
const exe=(data,...args)=>spawnSync(bin('smelter'),['--data-dir',data,...args],
  {cwd:dir,windowsHide:true,encoding:'utf8',timeout:15000,env:{...process.env,PATH:dir}});
const file=name=>join(serverDir,name);
const fingerprint=()=>readdirSync(serverDir,{recursive:true}).sort().map(name=>{
  const meta=statSync(file(name));
  return [name,meta.mtimeMs,meta.isFile()?createHash('sha256').update(readFileSync(file(name))).digest('hex'):null];
});
const secret=readFileSync(file('admin.token'),'utf8').trim();
function doctor(code,port,extra=[],data=serverDir){
  const before=fingerprint();
  const result=exe(data,'--json','doctor','--listen',port,...extra);
  assert.deepEqual(fingerprint(),before,'preflight changed server data');
  assert.ok(!(result.stdout+result.stderr).includes(secret));
  assert.ok(!(result.stdout+result.stderr).includes('private-sdk-marker'));
  assert.equal(result.status,code,result.stdout+result.stderr);
  const {version,ok,checks}=JSON.parse(result.stdout);
  assert.equal(version,1);
  assert.equal(ok,code===0);
  return Object.fromEntries(checks.map(check=>[check.name,check.code]));
}
const blocker=createServer();
function publisherDiagnostics(){
  const pub=join(dir,'private-sdk-marker'), folder=join(dir,'drop');
  const profile=id=>join(pub,'targets',id);
  const catalog=file('destinations.json');
  const save=(path,body)=>writeFileSync(path,JSON.stringify(body));
  const targets=['first','second'].map(id=>({id,project:id,label:'Steam '+id,adapter:{provider:'steam'}}));
  targets.push({id:'local',project:'first',label:'Folder',adapter:{provider:'folder',directory:folder}});
  const settings=()=>save(join(pub,'deploy.json'),{version:1,targets});
  const steam=(project,app_id,depot_id,steamcmd=process.execPath)=>save(join(profile(project),'steam.json'),
    {project,app_id,depot_id,branch:'qa',private_beta:true,steamcmd});
  const check=(expected,...args)=>{
    const r=exe(pub,'--json','deploy','check',...args);
    assert.doesNotMatch(r.stdout+r.stderr,/fake_builder|private-sdk-marker|synthetic_token/);
    assert.equal(r.status,expected,r.stdout+r.stderr);
    const {version,ok,checks}=JSON.parse(r.stdout);
    assert.equal(version,1);
    assert.equal(ok,expected===0);
    return Object.fromEntries(checks.map(c=>[c.target,c.code]));
  };
  mkdirSync(pub);settings();
  assert.deepEqual(check(1),{first:'steam_profile_missing',second:'steam_profile_missing',local:'folder_unavailable'});
  mkdirSync(folder);
  for(const id of ['first','second']) mkdirSync(profile(id),{recursive:true});
  steam('first',432,433);steam('second',432,999);
  assert.deepEqual(check(1),{first:'duplicate_scope',second:'duplicate_scope',local:'ok'});
  assert.equal(exe(pub,'deploy','export').status,1);
  steam('second',987,999,join(pub,'missing'));
  assert.deepEqual(check(1),{first:'steam_user_invalid',second:'steam_executable_unavailable',local:'ok'});
  steam('second',987,999);
  for(const id of ['first','second']) writeFileSync(join(profile(id),'steam-user.token'),'fake_builder');
  writeFileSync(join(pub,'publisher.token'),'fake_builder');
  assert.equal(check(1).second,'steam_user_invalid');
  writeFileSync(join(pub,'publisher.token'),'synthetic_token');
  const exported=exe(pub,'deploy','export');
  assert.equal(exported.status,0,exported.stderr);
  const valid=JSON.parse(exported.stdout);
  save(catalog,valid);
  const before=statSync(folder).mtimeMs;
  assert.equal(check(0,'--catalog',catalog).first,'steam_restore_not_configured');
  assert.equal(statSync(folder).mtimeMs,before);
  assert.equal(check(0,'--probe').local,'ok');
  assert.deepEqual(readdirSync(folder),[]);
  assert.equal(doctor(0,listen).destinations,'ok');
  targets[0].label='Changed';settings();
  assert.equal(check(1,'--catalog',catalog).first,'catalog_mismatch');
  valid.targets[1].destination='App 432 / Depot 999 / qa';
  save(catalog,valid);
  assert.equal(doctor(1,listen).destinations,'invalid_destinations');
  assert.equal(exe(serverDir,'serve','--listen',listen).status,1);
  writeFileSync(catalog,'{invalid private-sdk-marker');
  assert.equal(doctor(1,listen).destinations,'invalid_destinations');
  assert.equal(check(1,'--catalog',catalog).null,'invalid_destinations');
  unlinkSync(catalog);
}
try {
  const clean=doctor(0,listen,['--sdk',process.execPath]);
  assert.equal(clean.database,'not_initialized');
  assert.equal(clean.projects,'not_configured');
  assert.equal(clean.destinations,'not_configured');
  assert.equal(clean['sdk[1]'],'ok');
  assert.equal(clean.docker,'optional_missing');
  const required=doctor(1,listen,['--require','docker','--require','git','--require','lode','--sdk','private-sdk-marker']);
  for(const tool of ['git','lode','docker']) assert.equal(required[tool],'missing_tool');
  assert.equal(required['sdk[1]'],'missing_sdk');
  assert.equal(doctor(1,listen,[],join(dir,'no-data')).data,'data_unavailable');
  assert.equal(doctor(1,listen,['--host','wrong.example.invalid']).certificate,'invalid_certificate');

  blocker.listen(Number(new URL(serverUrl).port),'127.0.0.1');
  await once(blocker,'listening');
  assert.equal(doctor(1,listen).listen,'port_in_use');
  const occupied=exe(serverDir,'serve','--listen',listen);
  assert.equal(occupied.status,1,occupied.stderr);
  assert.match(occupied.stderr,/cannot bind/);
  assert.doesNotMatch(occupied.stderr,/Smelter listening/);
  await new Promise(resolve=>blocker.close(resolve));
  assert.equal(doctor(0,listen).database,'not_initialized');

  const server=await h.startServer();
  const online=exe(serverDir,'--json','doctor','--listen',listen);
  assert.equal(online.status,1);
  assert.ok(JSON.parse(online.stdout).checks.some(c=>c.code==='data_in_use'));
  await h.stop(server);
  assert.equal(doctor(0,listen).database,'ok');
  publisherDiagnostics();
  const text=exe(serverDir,'doctor','--listen',listen);
  assert.equal(text.status,0,text.stderr);
  assert.match(text.stdout,/Schema 9/);
  const db=new DatabaseSync(file('smelter.db'));
  try { db.exec('PRAGMA user_version=101'); } finally { db.close(); }
  assert.equal(doctor(1,listen).database,'invalid_schema');
  writeFileSync(file('projects.json'),JSON.stringify({projects:[{name:'bad',file:'bad.yml'}]}));
  writeFileSync(file('bad.yml'),'version: 1\njobs: ['+secret);
  assert.equal(doctor(1,listen).projects,'invalid_projects');
  const invalid=exe(serverDir,'serve','--listen',listen);
  assert.equal(invalid.status,1,invalid.stderr);
  assert.doesNotMatch(invalid.stderr,/Smelter listening/);
  writeFileSync(file('cert.pem'),secret);
  assert.equal(doctor(1,listen).certificate,'invalid_certificate');
  console.log('Read-only doctor, optional and required tools, secrets, SQLite, certificate and occupied port verified');
} finally {
  if(blocker.listening) blocker.close();
  await h.cleanup();
}
