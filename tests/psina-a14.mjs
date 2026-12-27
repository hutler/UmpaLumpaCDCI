// Run PSina's pinned A14 on an isolated checkout of PSina. No edits to
// its sources, bridge, OIDC, online authorization or mTLS implementation.
import assert from 'node:assert/strict';
import {createHash,randomUUID} from 'node:crypto';
import {readFileSync,writeFileSync,unlinkSync} from 'node:fs';
import {join,resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {execFileSync} from 'node:child_process';

const root=resolve(import.meta.dirname,'..');
const lab=resolve(process.argv[2]);
const fixtures=join(lab,'scripts');
const version=execFileSync(join(root,'target/debug',process.platform==='win32'?'smelter.exe':'smelter'),
  ['--version'],{encoding:'utf8',windowsHide:true}).trim().split(' ')[1];
assert.match(version,/^\d+\.\d+\.\d+$/);
const id=randomUUID();
function checked(name,expected) {
  const text=readFileSync(join(lab,name),'utf8').replaceAll('\r\n','\n');
  assert.equal(createHash('sha256').update(text).digest('hex'),expected,name);
  return text;
}
checked('adapters/smelter/bridge.mjs','08d2bb147e09c2b2c1a6a21ec308ddd8128e303ee5aaf274b4beaa1bfe9d90bb');
const fixture=checked('scripts/smelter-store.mjs','02a45dfe9440ad98f89b78a4617adc89ce513223ad11575efa11c8fa6f3d1b1d');
const suite=checked('scripts/test-smelter.mjs','f2b8a791e945929838358c28cdae6caeff25a673b5b943da66b3685ce4e31895');
const src=pathToFileURL(join(root,'scripts','psina-link.mjs')).href;
const sha=execFileSync('git',['rev-parse','HEAD'],{cwd:root,encoding:'utf8'}).trim();
const tree=execFileSync('git',['rev-parse','HEAD^{tree}'],{cwd:root,encoding:'utf8'}).trim();
const created=[];
function temporary(name,text) {
  const path=join(fixtures,name);
  writeFileSync(path,text,{flag:'wx'});
  created.push(path);
  return pathToFileURL(path).href;
}
process.chdir(lab);
try {
  for(const floor of [9,10]) {
    const name='fj8-'+id+'-'+floor;
    process.env.SMELTER_SEED_FLOOR=String(floor);
    process.env.SMELTER_SOURCE=sha;
    process.env.SMELTER_TREE=tree;
    const host=temporary(name+'-host.mjs',fixture
      .replace("resolve('product')",JSON.stringify(root))
      .replace('assert.equal(schema(),9)','assert.equal(schema(),'+floor+')')
      .replace('assert.equal(old.length,4)','assert.equal(old.length,'+(floor===9?4:5)+')')
      .replaceAll('?,?,?,?',floor===9?'?,?,?,?':'?,?,?,?,?')
      .replace('unsupported server schema 10','PSina managed data requires psina-stdio'));
    const script=suite
      .replace("await site.setMode('managed');", "await site.setMode('managed'); assert.equal(store.schema(),"+(floor+1000)+");")
      // Wait until SQLite has finished opening the WAL before history reads.
      .replace('    store.checkHistory();\n    const native=',"    await host.close(); assertFenced(store.root); host=launch(store.root);\n    assert.equal((await call({op:'protocol'})).protocol,1);\n    store.checkHistory();\n    const native=")
      .replace('./smelter-store.mjs',host)
      .replace("smelter:'1.2.2'",'smelter:'+JSON.stringify(version)+',protocol:1,floor:'+floor)
      .replace('store.schema(),10','store.schema(),'+(1000+floor))
      .replace('store.schema(),9','store.schema(),'+floor)
      .replace('smelter.json',name+'.json')
      .replace("['other','unregistered']",floor===9?"['other','unregistered']":"[null,'other','unregistered']")
      .replace('    const adapter=bridge',`
    assert.deepEqual(await call({op:'protocol'}),{protocol:1,format:1,version:${JSON.stringify(version)}});
    assert.equal(store.select("SELECT name FROM sqlite_schema WHERE name GLOB 'psina_*'").length,0);
    const adapter=bridge`)
      .replace('    const hidden=all.filter',`
    const {bindSmelterReader}=await import('${src}');
    const bind=session=>bindSmelterReader({session,installationId:site.installation,
      projectId:site.project,localProject:site.local_project});
    const exact={schema_version:1,installation_id:installation,project_id:site.project,local_project:project,
      pipeline_id:entries.find(r=>r.run===first.run).pipeline,run_id:first.run,attempt_id:first.attempt,
      artifact:{path:first.path,size:first.size,sha256:first.sha256},channel:{name:'qa',assignment_id:first.event}};
    const reader=bind(reviewer);
    assert.deepEqual(await reader.card(exact),{status:'succeeded'});
    // Time the real adapter's online checks separately from stdio, hashing and card lookups.
    const bytes=[], live=site.client;
    let checks=0, onlineMs=0;
    const timedClient={state:()=>live.state(),check:async fields=>{
      const startedAt=performance.now();
      try {return await live.check(fields);}
      finally {checks++; onlineMs+=performance.now()-startedAt;}
    }};
    const timedSite=Object.create(site,{client:{get:()=>site.client===live?timedClient:site.client}});
    const timedSession=await adapter.signIn(timedSite,await site.login(artists.a));
    const startedAt=performance.now();
    try {await bind(timedSession).download(exact,async b=>bytes.push(b));}
    finally {timedSession.logout();}
    assert(checks>=bytes.length && bytes.length>0);
    console.log('F14 download',JSON.stringify({bytes:first.size,chunks:bytes.length,checks,
      onlineMs:Math.round(onlineMs),totalMs:Math.round(performance.now()-startedAt)}));
    assert.equal(hash(Buffer.concat(bytes)),first.sha256);
    await assert.rejects(reader.card({...exact,attempt_id:randomUUID()}));
    await assert.rejects(reader.card({...exact,local_project:'other'}));
    const transient=await sign();
    await assert.rejects(bind(art).download(exact,async()=>assert.fail('card without runs.read')),{code:'unavailable'});
    await assert.rejects(bind(transient).download(exact,async()=>transient.logout()),{code:'unavailable'});
    await assert.rejects(bind(transient).card(exact),{code:'unavailable'});
    const hidden=all.filter`)
      .replace('    const current=await art.run',`
    await assert.rejects(reader.download(exact,async()=>assert.fail('stale bytes')));
    const current=await art.run`)
      .replace("    await site.setMode('standalone');",`
    site.stopAdapter();
    await assert.rejects(reader.card(exact),{code:'unavailable'});
    await site.startAdapter();
    await site.setMode('standalone');`);
    await import(temporary(name+'.mjs',script));
  }
} finally {
  for(const path of created) unlinkSync(path);
}
