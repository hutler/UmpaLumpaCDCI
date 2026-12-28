// Run from the Smelter checkout with a disposable PSina source lab. The
// baseline option simulates ONLY the unpublished extension, never OIDC or ACLs.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {readFileSync,mkdtempSync,copyFileSync,writeFileSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {pathToFileURL} from 'node:url';
import {spawnSync,execFileSync} from 'node:child_process';
import {openSmelterHost} from '../scripts/psina-host.mjs';
import {manageSite} from '../scripts/m10-site.mjs';
import {browserCheck} from './m10-browser.mjs';
import {prepareManagedTide} from './m10-worker-helper.mjs';
import {machineTargets,grants} from './m10-grants.mjs';
import {matrix,extensionTransport,capabilities} from '../scripts/m10-authority.mjs';

const sm=resolve('.'),psina=resolve(process.argv[2]);
const baseline=process.argv.includes('--baseline');
const exe=name=>name+(process.platform==='win32'?'.exe':'');
const bin=name=>join(sm,'target/debug',exe(name));
const run=(file,...args)=>execFileSync(file,args,{windowsHide:true,encoding:'utf8',timeout:60000}).trim();
const samples=JSON.parse(readFileSync(join(sm,'docs/integrations/m10-examples.json')));
assert.deepEqual(matrix,samples.operation_matrix);
process.chdir(psina);
const load=p=>import(pathToFileURL(join(psina,p)));
const {withProduct}=await load('scripts/product-lab.mjs');
const {peer}=await load('scripts/mtls.mjs');
const {access}=await load('scripts/access-lab.mjs');
const {exchange}=await load('scripts/account-lab.mjs');
const {createClient}=await load('examples/oidc/client.mjs');
const {Adapter,createTransport}=await load('examples/adapter/client.mjs');
const {bridge}=await load('adapters/smelter/bridge.mjs');
const joint=!baseline && process.env.SMELTER_M10_JOINT==='1';
// Restart the disposable issuer at its original HTTPS and mTLS addresses.
if(joint) process.env.PSINA_MAINTENANCE='1';
await withProduct(async({lab,db,owner,artists,product,connect})=>{
  const root=join(db.root,'installed'),setup=bin('smelter-setup');
  const pkg=mkdtempSync(join(db.root,'package-'));
  for(const name of ['smelter','smelter-agent','smelter-game','smelter-setup'])
    copyFileSync(bin(name),join(pkg,exe(name)));
  const key=join(db.root,'temporary.key'),signer=join(sm,'scripts/sign-release.mjs');
  const pub=run(process.execPath,signer,'keygen',key).match(/[0-9a-f]{64}/)[0];
  run(process.execPath,signer,'sign-m10',key,pkg);
  run(setup,'install',root,'--component','server','--key',pub,'--package',pkg);
  const data=join(root,'data');
  const binary=run(setup,'path',root);
  const r=spawnSync('cargo',['test','--locked','-p','smelter','--bin','smelter',
    'server::channels::tests::psina_seed','--','--ignored','--exact'],{cwd:sm,stdio:'inherit',
    windowsHide:true,env:{...process.env,SMELTER_SEED:data},timeout:240000});
  assert.equal(r.status,0);
  const installation='smelter',subject=artists.a.id,local_id='artist';
  const admin=async(action,body={},who=owner)=>{
    const response=await who.client.post('adapter',{action,installation,...body});
    assert.equal(response.status,200,action);
    return response.body;
  };
  const tls=name=>readFileSync(join(db.root,'tls',name+'.pem'));
  const options={installation,origin:lab.adapterBase,ca:lab.ca,cert:tls('a-cert'),key:tls('a-key')};
  const real=extensionTransport(options);
  const send=createTransport(options);
  const redirectUri='https://127.0.0.1:8443/callback';
  const {client_id:clientId,client_secret:clientSecret}=lab.command('oidc-client','web',redirectUri,
    new URL('/backchannel',redirectUri).href);
  const rp=await createClient({issuer:lab.base,clientId,clientSecret,redirectUri,ca:lab.ca});
  const accounts=[{subject,local_id,memberships:['tide','other'].map(project_id=>({
    project_id,local_project:project_id,rights:matrix.human,channels:['qa','release-candidate']}))}];
  if(joint) accounts.push({subject:artists.b.id,local_id:'viewer',memberships:[
    {project_id:'tide',local_project:'tide',rights:['runs.read'],channels:[]}]});
  const config=join(db.root,'operator.json'),secret=join(db.root,'secret');
  const pem=k=>join(db.root,'tls',k+'.pem');
  writeFileSync(secret,clientSecret,{mode:0o600});
  const file=join(db.root,'managed.sqlite');
  const binding={installation,issuer:lab.base,clientId,origin:lab.adapterBase,redirectUri};
  writeFileSync(config,JSON.stringify({...binding,version:1,root,setup,accounts,psina,file,secret,
    cert:pem('a-cert'),key:pem('a-key'),ca:pem('ca'),webKey:pem('key'),webCert:pem('cert')}),{mode:0o600});
  const cli=join(dirname(binary),'scripts/m10-host.mjs');
  let offline=false,host,site;
  const post=async question=>{
    if(offline) throw Error('offline');
    if(!baseline) return real(question);
    assert.equal(question.action,'capabilities');
    return {...question,operation_matrix:samples.operation_matrix,contract_version:1,capability_version:1};
  };
  async function open() {
    host=await openSmelterHost(binary,data);
    site=manageSite({host,installation,accounts,file:join(db.root,'managed.sqlite'),Adapter,bridge,rp,post,
      send:body=>{if(offline) throw Error('offline');return send(body);}});
  }
  async function close(){await site?.close();await host?.close();site=null;host=null;}
  const read={operation:'runs.read',object_type:'project',object_id:'tide'};
  const qa={operation:'channel.package',object_type:'channel',object_id:'qa'};
  const start={...read,operation:'build.start'};
  const log={...read,operation:'logs.read'};
  const publish={...read,operation:'build.publish'};
  const candidate={...qa,object_id:'release-candidate'};
  async function grant(project,target,principal=subject) {
    const profile=randomUUID(),rules=[{...target,product:'smelter',installation_id:installation,days:2}];
    const {version}=await access(owner,'publish',{project,profile,expected:0,rules});
    const expires=new Date(Date.now()+86400000).toISOString();
    const batch=await access(owner,'draft',{project,profile,version,subject:principal,teams:[],expires});
    let [row]=batch.requests;
    for(const [actor,action] of [[owner,'submit'],[owner,'lead'],[product,'owner']])
      row=await access(actor,action,{id:row.id,expected:row.version});
    await site.sync();
    return row.id;
  }
  const authorize=async(url,who=artists.a)=>{
    const response=await exchange(new URL(url),lab.ca,'GET',{Cookie:who.client.cookie});
    assert.ok([302,303].includes(response.status));
    return response.headers.location;
  };
  async function login(who) {
    await site.sync();
    const a=await site.authority.start();
    return site.authority.finish(a,await authorize(a.url,who));
  }
  const page={limit:10,offset:0};
  const tide=!baseline && process.env.SMELTER_M10_TIDE==='1'?await prepareManagedTide(bin('smelter-game')):null;
  try {
    await admin('register',{product:'smelter',fingerprint:peer(lab,'a').fingerprint,owner:product.id,
      adapter_version:'1.0',contract_version:1,capability_version:1});
    const secondInstallation='smelter-b';
    await admin('register',{installation:secondInstallation,product:'smelter',
      fingerprint:peer(lab,'b').fingerprint,owner:product.id,
      adapter_version:'1.0',contract_version:1,capability_version:1});
    const wrong=createTransport({...options,installation:secondInstallation});
    await assert.rejects(wrong({action:'hello'}),{status:403});
    await admin('bind-client',{client_id:clientId});
    assert.ok((await db.app.query('SELECT psina.create_project($1,$2,$3) AS ok',[owner.id,'other','Other'])).rows[0].ok);
    for(const project of ['tide','other']) {
      const targets=project==='tide'?[read,qa,start,log,candidate,publish]:[{...read,object_id:project}];
      if(!baseline && project==='tide') targets.push(...machineTargets);
      await admin('map',{project,local_project:project,targets:targets.map(t=>({...t,local_role:t.operation}))});
    }
    const {id,challenge}=await admin('begin-link',{},artists.a);
    const link={id,local_id,subject,confirmed:true};
    const linkHost=input=>{
      const result=spawnSync(process.execPath,[cli,config,'link'],{input:JSON.stringify(input),
        windowsHide:true,encoding:'utf8',timeout:30000});
      assert.equal(result.status,0,result.stdout);
      assert.ok(JSON.parse(result.stdout).result.ok);
    };
    linkHost({...link,action:'prove',challenge});
    await admin('consent',{id,local_id,accept:true},artists.a);
    linkHost({...link,action:'activate',receipt_id:randomUUID()});
    if(joint) {
      const {id,challenge}=await admin('begin-link',{},artists.b);
      const viewer={id,local_id:'viewer',subject:artists.b.id,confirmed:true};
      linkHost({...viewer,action:'prove',challenge});
      await admin('consent',{id,local_id:'viewer',accept:true},artists.b);
      linkHost({...viewer,action:'activate',receipt_id:randomUUID()});
    }
    const checkHost=()=>JSON.parse(run(process.execPath,cli,config,'status'));
    if(!baseline) assert.equal(checkHost().result.ready,false);
    await open();
    const initial=await site.sync();
    if(baseline) await assert.rejects(capabilities(real,initial));
    assert.equal(initial.ready,false);
    for(const mode of ['pilot','managed']) {
      const pilot=mode==='pilot'?[local_id]:[];
      const {report_hash}=await site.inspect();
      const {inventory_id}=await site.inventory({mode,pilot,report_hash,recovery_verified:true});
      await admin('mode',{inventory_id,mode,pilot,confirm:true});
      const status=await site.sync();
      assert.equal(status.mode,mode);
      assert.equal(status.ready,mode==='managed');
    }
    await assert.rejects(login());
    const readId=await grant('tide',read);
    await grant('tide',qa);
    await grant('tide',start);
    await grant('tide',log);
    await grant('tide',candidate);
    await grant('tide',publish);
    await grant('other',{...read,object_id:'other'});
    await assert.rejects(login(artists.b));
    const viewerId=joint && await grant('tide',read,artists.b.id);
    async function revokeViewer() {
      const {requests}=await access(owner,'matrix',{project:'tide',subject:artists.b.id});
      const row=requests.find(r=>r.id===viewerId);
      assert.equal(row.status,'confirmed');
      await access(owner,'revoke',{id:viewerId,expected:row.version});
    }
    const a=await site.authority.start();
    const other=lab.command('oidc-client','web',redirectUri,new URL('/other',redirectUri).href);
    const foreign=await createClient({issuer:lab.base,redirectUri,ca:lab.ca,
      clientId:other.client_id,clientSecret:other.client_secret});
    const url=new URL((await foreign.start()).url);
    url.searchParams.set('state',a.state);
    url.searchParams.set('nonce',a.nonce);
    url.searchParams.set('code_challenge',new URL(a.url).searchParams.get('code_challenge'));
    await assert.rejects(site.authority.finish(a,await authorize(url)));
    const timer=setInterval(()=>site.sync().catch(()=>{}),1500);
    timer.unref();
    if(process.env.SMELTER_PLAYWRIGHT) {
      await site.sync();
      await browserCheck({site,redirectUri,accounts,tls,cookie:artists.a.client.cookie,issuer:lab.base});
    }
    const session=await login();
    assert.deepEqual(session.choices,['tide','other']);
    const {epoch}=await session.select('tide');
    await assert.rejects(host.call({op:'m10-membership',installation:secondInstallation,
      local_id,subject,project_id:'tide',project:'tide'}));
    const runs=await session.run(epoch,'runs',page);
    const old=await session.run(epoch,'head',{channel:'qa'});
    const rc=await session.run(epoch,'head',{channel:'release-candidate'});
    const publishQa={channel:'qa',run:rc.run,attempt:rc.attempt,sha256:rc.sha256,
      expected_id:old.event,confirm:true,request_id:randomUUID()};
    await assert.rejects(session.run(epoch,'publish',{...publishQa,expected_id:randomUUID()}));
    await session.run(epoch,'publish',publishQa);
    const head=await session.run(epoch,'head',{channel:'qa'});
    assert.equal(head.attempt,rc.attempt);
    assert.notEqual(head.event,old.event);
    await assert.rejects(session.run(epoch,'package',{channel:'qa',run:old.run,attempt:old.attempt,
      event:old.event,sha256:old.sha256,offset:0}));
    assert.ok(runs.items.some(i=>i.run===head.run));
    let built;
    if(!baseline) {
      const {signerFromKey}=await load('examples/adapter/proof.mjs');
      built=await grants({site,tide,call:host.call,owner,signerFromKey,session,epoch,binary:bin('smelter'),data,root:db.root,head,
        pipeline_id:runs.items.find(i=>i.run===head.run).pipeline});
    }
    await assert.rejects(session.run(epoch,'head',{channel:'unregistered'}));
    await assert.rejects(session.run(epoch,'runs',{...page,actor:artists.b.id}));
    const {pipeline}=await session.run(epoch,'start',{request_id:randomUUID()});
    assert.ok((await site.authority.origin(pipeline)).allowed);
    const switched=await session.select('other');
    assert.throws(()=>session.run(epoch,'runs',page));
    await assert.rejects(site.authority.origin(pipeline));
    const others=await session.run(switched.epoch,'runs',page);
    assert.ok(others.items.length && others.items.every(i=>!runs.items.some(j=>j.run===i.run)));
    await assert.rejects(session.run(switched.epoch,'report',{run:head.run,attempt:head.attempt}));
    await session.logout();
    assert.equal(session.active(),false);
    const second=await login();
    clearInterval(timer);
    await close();
    if(!baseline) assert.equal(checkHost().result.ready,true);
    await open();
    assert.equal(second.active(),false);
    assert.equal(site.ready(),false);
    await site.sync();
    const live=await login();
    const selected=await live.select('tide');
    offline=true;
    await assert.rejects(live.run(selected.epoch,'runs',page));
    await assert.rejects(site.sync());
    assert.equal(live.active(),false);
    offline=false;
    await site.sync();
    if(joint) {
      assert.ok(tide && built && process.env.SMELTER_PLAYWRIGHT);
      const {jointCheck}=await import('./m10-joint.mjs');
      const poll=setInterval(()=>site.sync().catch(()=>{}),1500);
      try {
        await jointCheck({connect,lab,db,artists,psina,site,accounts,binding,tls,built,revokeViewer});
      } finally {clearInterval(poll);}
      await site.sync();
    }
    const fresh=await login();
    const next=await fresh.select('tide');
    const row=(await access(owner,'matrix',{project:'tide',subject})).requests.find(r=>r.id===readId);
    assert.equal(row.status,'confirmed');
    await access(owner,'revoke',{id:readId,expected:row.version});
    await assert.rejects(async()=>fresh.run(next.epoch,'runs',page));
    await site.sync();
    await assert.rejects(async()=>fresh.run(next.epoch,'runs',page));
    console.log(JSON.stringify({ok:true,oidc:true,mtls:true,projects:2,extension:baseline?'simulated':'live'}));
  } finally {try {await close();} finally {await tide?.cleanup();}}
});
