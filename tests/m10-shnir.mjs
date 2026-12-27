// Disposable, synthetic M10 fixture. Use the same withProduct as the other
// clients, but give Shnir its own mTLS identity, issuer client and local user.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {randomUUID} from 'node:crypto';
import {mkdtempSync,readFileSync,writeFileSync} from 'node:fs';
import {isAbsolute,join,resolve} from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';
import {pathToFileURL} from 'node:url';
import {bindShnirReader,shnirBuild} from '../scripts/m10-shnir.mjs';

const load=(root,file)=>import(pathToFileURL(join(root,file)));
const project='tide',actor='artist',installation='shnir-tide';
const target={installation_id:'smelter',project_id:project,local_project:project};

// Before enrollment only, create and verify the association through the real
// product APIs. Shnir's CI record has run and attempt fields. For this fixture
// the registered build ID is the Smelter pipeline ID.
async function seed({cli,data,root,build}) {
  const file=(name,body)=>{
    const path=join(data,name+'.json');
    writeFileSync(path,JSON.stringify(body),{mode:0o600,flag:'wx'});
    return path;
  };
  for(let i=0;;i++) {
    try { cli('admin','whoami'); break; }
    catch(error) { if(i>=100) throw error; await delay(100); }
  }
  cli('admin','projects','create',project,'Tide');
  for(const [name,role] of [[actor,'reader'],['builder','publisher'],['sender','ingest']])
    cli('admin','token','issue',project,name,role,'--out',join(data,name+'.token'));
  const {pipeline_id:build_id,run_id,attempt_id}=build;
  const ci={provider:'smelter',instance:build.installation_id,project:build.local_project,run_id,attempt_id};
  const manifest={schema_version:1,build_id,ci,release:'m10',platform:process.platform+'-x64'};
  cli('builder','builds','register',project,file('manifest',manifest));
  const example=JSON.parse(readFileSync(join(root,'examples/event.json')));
  const event_id=randomUUID();
  cli('sender','send',project,file('event',{...example,event_id,build_id,occurred_at:new Date().toISOString()}));
  // A 202 queues work. The native worker assigns the issue asynchronously.
  const until=Date.now()+15000;
  while(!cli(actor,'issues','list',project).items.length) {
    assert.ok(Date.now()<until,'Shnir issue grouping timed out');
    await delay(100);
  }
  const event=cli(actor,'events','show',project,event_id);
  assert.equal(event.project_id,project);
  assert.equal(event.build.build_id,build_id);
  assert.deepEqual(event.build.ci,ci);
  const {issue_id,revision,count}=cli(actor,'issues','show',project,event.issue_id);
  assert.equal(issue_id,event.issue_id);
  assert.equal(count,1);
  return {issue_id,revision,build:shnirBuild({schema_version:1,project_id:project,
    installation_id:event.build.ci.instance,local_project:event.build.ci.project,pipeline_id:event.build.build_id,
    run_id:event.build.ci.run_id,attempt_id:event.build.ci.attempt_id},target)};
}

export async function shnirPeer({connect,db,artists,psina,build,root=process.env.SHNIR_ROOT,
  redirectUri='https://127.0.0.2:8443/callback',peerName='c'}) {
  build=shnirBuild(build,target);
  assert.ok(isAbsolute(root??''),'Set SHNIR_ROOT to the built Shnir rc.2 checkout');
  const {supervise}=await load(root,'suite/channel.mjs');
  const {instance,libraries}=await load(root,'suite/runtime.mjs');
  const {release}=await load(root,'suite/profile.mjs');
  const {scopes}=await load(root,'suite/bridge.mjs');
  const {spare}=await load(psina,'scripts/lode-server.mjs');
  await libraries(psina);
  const exe=join(root,'target/debug',process.platform==='win32'?'shnir.exe':'shnir');
  const dir=mkdtempSync(join(db.root,'shnir-')),data=join(dir,'data');
  const listen='127.0.0.1:'+await spare();
  function run(args,command='version') {
    const r=spawnSync(exe,args,{cwd:dir,encoding:'utf8',timeout:15000,windowsHide:true});
    // Neither credentials nor raw payloads are suitable for CI diagnostics.
    if(r.status!==0) throw Error('Shnir CLI failed ('+r.status+'): '+command);
    return r.stdout.trim();
  }
  const cli=(name,...args)=>JSON.parse(run(['--data-dir',data,'--server','https://'+listen,'--json',
    ...name?['--token-file',join(data,name+'.token')]:[],...args],args[0]));
  assert.equal(release,'1.0.0-rc.2');
  assert.equal(run(['--version']),'shnir '+release);
  cli(null,'init');
  const ch=supervise(exe,data,listen);
  try {
    const record=await seed({cli,data,root,build});
    const entry={installation_id:installation,project_id:project,local_project:project,product_version:release,
      adapter_version:'1.0',contract_version:1,capability_version:1,capabilities:['detail.read']};
    const owner={actor,subject:artists.a.id};
    const ins=instance({project_id:project,products:{shnir:entry}},owner,ch.call);
    const {adapter}=ins;
    const detail=scopes(project,true).find(t=>t.operation==='detail.read');
    assert.ok(detail);
    const site=await connect({name:'a',kind:'shnir',installation,peerName,redirectUri,targets:[detail],
      local_project:project,local_id:actor,inventory:{authorship:[actor]},adapter,
      prove:()=>adapter.identify(readFileSync(join(data,actor+'.token'),'utf8').trim())});
    assert.ok(site.subject===owner.subject);
    await site.setMode('pilot');
    await site.setMode('managed');
    const inventory=await ins.inventory();
    assert.ok(inventory.linked && inventory.schema===5 && inventory.mode==='managed');
    const source={...entry,client_id:site.clientId,issuer:site.issuer};
    const reader=login=>bindShnirReader({site,adapter,login,source,target,record});
    async function checkPins(login) {
      const options={site,adapter,login,source,target,record};
      const change=patch=>bindShnirReader({...options,source:{...source,...patch}});
      for(const patch of [{product_version:'1.0.0-rc.1'},{contract_version:2},{adapter_version:'0.9'}])
        await assert.rejects(change(patch),{code:'unsupported_version'});
      await assert.rejects(change({capabilities:['summary.read']}),{code:'unsupported_operation'});
      await assert.rejects(change({installation_id:'other'}),{code:'denied'});
      for(const patch of [{installation_id:'other'},{local_project:'other'},{project_id:'other'},
        {attempt_id:null},{url:'https://example.invalid'},{token:'invalid'}])
        assert.throws(()=>shnirBuild({...build,...patch},target),{code:'binding_mismatch'});
      const stale=await bindShnirReader({...options,record:{...record,revision:record.revision+1}});
      await assert.rejects(stale(),{code:'stale_reference'});
      stale.close();
      const read=await reader(login);
      assert.deepEqual(await read(),record);
      read.close();
      await assert.rejects(read(),{code:'denied'});
      console.log('PASS Shnir rc.2 issue version, exact CI coordinates, incompatible profile and stale link');
    }
    return {site,issue:record.issue_id,grant:()=>site.grant(detail),revoke:options=>site.revoke(detail,options),
      reader,checkPins,close:ch.close};
  } catch(error) {
    await ch.close();
    throw error;
  }
}

// Independent local smoke test. These three random IDs do not prove a read at
// Smelter. The joint browser check supplies actual IDs and verifies the target.
if(import.meta.main) {
  const psina=resolve(process.argv[2]);
  process.chdir(psina);
  const {withProduct}=await load(psina,'scripts/product-lab.mjs');
  await withProduct(async context=>{
    const build={schema_version:1,...target,pipeline_id:randomUUID(),run_id:randomUUID(),attempt_id:randomUUID()};
    const peer=await shnirPeer({...context,psina,build});
    try {
      const {site}=peer;
      await assert.rejects(peer.reader(await site.login()),{code:'denied'});
      await peer.grant();
      await assert.rejects(peer.reader(await site.login(context.artists.b)),{code:'denied'});
      const login=await site.login();
      await assert.rejects(peer.reader({...login,kind:'agent'}),{code:'denied'});
      await peer.checkPins(login);
      const read=await peer.reader(login);
      const card=await read();
      assert.equal(card.issue_id,peer.issue);
      assert.deepEqual(card.build,build);
      card.build.run_id=randomUUID();
      assert.deepEqual((await read()).build,build);
      await peer.revoke({offline:true});
      await assert.rejects(read(),{code:'denied'});
      await site.sync();
      await peer.grant();
      await assert.rejects(read(),{code:'denied'});
      const fresh=await peer.reader(await site.login());
      assert.deepEqual((await fresh()).build,build);
      await context.lab.shutdown();
      await assert.rejects(fresh(),{code:'denied'});
      console.log('PASS Shnir managed detail, subject, role, unsynced revoke, stale session and issuer loss');
    } finally { await peer.close(); }
  });
}
