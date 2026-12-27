// Real T249 fixture. Import from a shared withProduct test or invoke directly
// with the prepared PSina directory and an absolute LODE_BIN.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {readFileSync,writeFileSync,unlinkSync} from 'node:fs';
import {isAbsolute,join,resolve} from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {fileURLToPath,pathToFileURL} from 'node:url';
import {bindLodeReader,lodePreview} from '../scripts/m10-lode.mjs';

const load=(root,name)=>import(pathToFileURL(join(root,name)));
const revision={object_type:'revision',object_id:'rev2',operation:'revision.read'};
const safeEnv=()=>Object.fromEntries(Object.entries(process.env)
  .filter(([k])=>/^(path|home|userprofile|systemroot|windir|comspec|temp|tmp|tmpdir|pathext)$/i.test(k)));

// The CLI can check the public profile offline. It cannot certify the build's
// T249 response or grant access. Both are exercised with real reads below.
function checkProfile(bin,root) {
  const file=fileURLToPath(new URL('../docs/integrations/m10-suite.json',import.meta.url));
  const result=spawnSync(bin('lode'),['--json','doctor','--profile',file],{
    cwd:root,windowsHide:true,timeout:30000,encoding:'utf8',
    env:{...safeEnv(),LODE_CONFIG_DIR:join(root,'doctor-profile')}});
  assert.equal(result.status,0,'Lode profile compatibility');
  const report=JSON.parse(result.stdout);
  assert.ok(report.ok && report.profile_compatible && !report.pinned_read && !report.online_checked);
  const entry=JSON.parse(readFileSync(file,'utf8')).installations.find(s=>s.product==='lode');
  assert.equal(entry.product_version,report.version);
  assert.deepEqual(entry.capabilities,[revision.operation]);
  return entry;
}

// Register evidence before linking. The fixture owns the disposable database.
// Neither the reader nor any browser gets this access or the seed credential.
async function advance(source,bin,target) {
  const {dir,original,upstream,api}=source;
  assert.deepEqual(target,{depot:'game',branch:'main',path:'Content/Environment/rock.txt',revision:2});
  const file=join(dir,'advance-key'),cwd=join(dir,'seed');
  writeFileSync(file,original,{mode:0o600,flag:'wx'});
  try {
    writeFileSync(join(cwd,target.path),'Changed at HEAD\n');
    const result=spawnSync(bin('lode'),['--json','commit','-A','-m','advance HEAD'],{
      cwd,windowsHide:true,timeout:45000,env:{...safeEnv(),LODE_CONFIG_DIR:join(dir,'seed-profile'),
        LODE_TOKEN_FILE:file,LODE_SERVER:upstream,LODE_PROXY:''}});
    assert.equal(result.status,0,'Lode commit r3');
  } finally {unlinkSync(file);}
  async function get(suffix) {
    const {status,data}=await api('/depots/game/'+suffix,{token:original});
    assert.equal(status,200);
    return data;
  }
  const {branches}=await get('branches');
  assert.equal(branches.find(b=>b.name===target.branch)?.head_rev,3);
  async function object(rev) {
    const tree=await get('tree?rev='+rev+'&path=Content/Environment');
    assert.equal(tree.rev,rev);
    const id=tree.entries.find(e=>e.name==='rock.txt')?.id;
    assert.match(id,/^[a-f0-9]{64}$/);
    return id;
  }
  const object_id=await object(2),headId=await object(3);
  assert.notEqual(object_id,headId);
  const sql=new DatabaseSync(join(dir,'meta.db'),{readOnly:true});
  try {
    const rows=sql.prepare("SELECT id FROM depot WHERE name='game' AND deleted_at IS NULL").all();
    assert.equal(rows.length,1);
    const depot_id=rows[0].id;
    assert.ok(Number.isSafeInteger(depot_id) && depot_id>0);
    const ref=Object.freeze({...target,installation_id:source.installation,depot_id,object_id});
    return {ref,headId};
  } finally {sql.close();}
}

export async function lodePeer({connect,db,psina,peerName='d',redirectUri='https://127.0.0.3:8443/callback'}) {
  assert.ok(isAbsolute(process.env.LODE_BIN??''),'Set LODE_BIN to the T249 debug directory');
  const {lodeServer,bin}=await load(psina,'scripts/lode-server.mjs');
  const {seed,target}=await load(psina,'scripts/lode-depot.mjs');
  const {scope}=await load(psina,'adapters/lode/work.mjs');
  const entry=checkProfile(bin,db.root);
  const source=await lodeServer(db,'a');
  try {
    await seed(source);
    const {ref,headId}=await advance(source,bin,target);
    const {adapter,installation,local_id,prove}=source;
    const site=await connect({peerName,redirectUri,installation,local_id,local_project:ref.depot,
      prove,adapter,targets:[revision]});
    site.loginTarget=site.targets[0];
    await site.setMode('pilot');
    await site.setMode('managed');
    const profile={...entry,...entry.projects[0],issuer:site.issuer,client_id:site.clientId,
      depot_id:ref.depot_id,branch:ref.branch};
    const bind=(login,source)=>bindLodeReader({site,adapter,scope,login,source,ref,revisionId:revision.object_id});
    const reader=login=>bind(login,profile);
    async function checkPins(login) {
      for(const field of ['product_version','adapter_version','contract_version','capability_version'])
        await assert.rejects(bind(login,{...profile,[field]:'unsupported'}),{code:'unsupported_version'});
      await assert.rejects(bind(login,{...profile,capabilities:['revision.read','path.read']}),
        {code:'unsupported_operation'});
      for(const kind of ['agent','service'])
        await assert.rejects(reader({...login,kind}),{code:'unavailable'});
      const read=await reader(login);
      try {
        const observed=await read(ref);
        assert.deepEqual(observed,{...ref,size:12,prefix_base64:Buffer.from('Environment\n').toString('base64')});
        for(const patch of [{installation_id:'other'},{branch:'other'},{depot:'other'},
          {path:'Content/Private/rock.txt'},{revision:3},{depot_id:ref.depot_id+1},{object_id:headId}]) {
          await assert.rejects(read({...ref,...patch}),{code:'unavailable'});
          assert.throws(()=>lodePreview(ref,{...observed,...patch}),{code:'stale_reference'});
        }
        const {depot_id,...legacy}=observed;
        assert.throws(()=>lodePreview(ref,legacy),{code:'unsupported_operation'});
        assert.throws(()=>lodePreview(ref,{...observed,prefix_base64:''}),{code:'unavailable'});
        assert.deepEqual(lodePreview(ref,{...observed,receipt_id:'private'}),observed);
      } finally {await read.close();}
      await assert.rejects(read(ref));
      // Intentionally misregister the trusted mapping to exercise loded's
      // independent binding check after a successful online decision.
      const {token}=await adapter.signIn(site,login);
      const {token_id}=await adapter.whoami(token);
      try {
        for(const patch of [{depot_id:ref.depot_id+1},{object_id:headId}]) {
          const wrong={...ref,...patch};
          const work=scope({adapter,installation,project:site.project,send:site.send,
            objects:new Map([['rev2',wrong]]),executors:new Map()});
          await assert.rejects(work.read(token,'rev2',wrong),{status:403});
        }
      } finally {await adapter.logout(token,token_id);}
      console.log('PASS Lode T249 r2 at HEAD r3, distinct content, depot and file ID checks');
    }
    return {site,ref,reader,checkPins,grant:()=>site.grant(revision),
      revoke:options=>site.revoke(revision,options),close:source.close};
  } catch(error) {await source.close();throw error;}
}

if(import.meta.main) {
  const psina=resolve(process.argv[2]);
  process.chdir(psina);
  process.env.PSINA_MAINTENANCE='1'; // Keep the registered issuer and mTLS ports after restart.
  const {withProduct}=await load(psina,'scripts/product-lab.mjs');
  await withProduct(async context=>{
    const peer=await lodePeer({...context,psina});
    try {
      const login=await peer.site.login();
      await assert.rejects(peer.reader(login));
      await peer.grant();
      await assert.rejects(peer.reader(await peer.site.login(context.artists.b)));
      await peer.checkPins(login);
      const read=await peer.reader(login);
      await read(peer.ref);
      await peer.revoke({offline:true});
      await assert.rejects(read(peer.ref));
      await peer.site.sync();
      await peer.grant();
      await assert.rejects(read(peer.ref));
      const fresh=await peer.reader(await peer.site.login());
      await fresh(peer.ref);
      await context.lab.shutdown();
      await assert.rejects(fresh(peer.ref));
      await context.lab.restart();
      await peer.site.sync();
      await assert.rejects(fresh(peer.ref));
      const restored=await peer.reader(await peer.site.login());
      await restored(peer.ref);
      await restored.close();
      console.log('PASS Lode denied without grant, wrong subject, unsynced revocation, stale session and issuer loss');
    } finally {await peer.close();}
  });
}
