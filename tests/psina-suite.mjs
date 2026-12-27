// The same stopped Tide data directory that produced Shnir's pinned
// result is enrolled with the PSina lab. No use of a reader token here.
import assert from 'node:assert/strict';
import {randomBytes,createHash,randomUUID} from 'node:crypto';
import {join,resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {runTide} from './psina-tide.mjs';
import {openSmelterHost} from '../scripts/psina-host.mjs';
import {bindSmelterReader} from '../scripts/psina-link.mjs';

const root=resolve(import.meta.dirname,'..');
const lab=resolve(process.argv[2]);
const binary=join(root,'target/debug',process.platform==='win32'?'smelter.exe':'smelter');
process.chdir(lab);
const {withProduct}=await import(pathToFileURL(join(lab,'scripts/product-lab.mjs')));
const {bridge}=await import(pathToFileURL(join(lab,'adapters/smelter/bridge.mjs')));
const receipt=await runTide(async evidence=>{
  const {dir,project,pipeline_id,run_id,attempt_id}=evidence;
  await withProduct(async ({connect})=>{
    const host=await openSmelterHost(binary,dir);
    try {
      const installation='smelter';
      const code=randomBytes(32).toString('hex');
      const digest=createHash('sha256').update(code).digest('hex');
      const target={object_type:'project',object_id:project,operation:'runs.read'};
      const accounts=new Map([['tester',{project,digest,rights:['runs.read'],channels:[]}]]);
      const adapter=bridge({installation,call:host.call,accounts});
      const site=await connect({installation,kind:'smelter',local_id:'tester',
        local_project:project,adapter,targets:[target],prove:()=>adapter.identify(code)});
      await site.setMode('pilot');
      await site.setMode('managed');
      const sign=async()=>adapter.signIn(site,await site.login());
      const ref={schema_version:1,installation_id:installation,project_id:site.project,
        local_project:project,pipeline_id,run_id,attempt_id};
      const read=session=>bindSmelterReader({session,installationId:site.installation,
        projectId:site.project,localProject:site.local_project});
      const denied=p=>assert.rejects(p,{code:'unavailable'});
      const before=await sign();
      await denied(read(before).card(ref));
      await site.grant(target);
      await denied(read(before).card(ref));
      const session=await sign();
      const reader=read(session);
      assert.deepEqual(await reader.card(ref),{status:'failed'});
      const report=await session.run('report',{run:run_id,attempt:attempt_id});
      assert.equal(report.result,'crash');
      await denied(reader.card({...ref,attempt_id:randomUUID()}));
      await denied(reader.card({...ref,installation_id:'other'}));
      await site.revoke(target);
      await denied(reader.card(ref));
      await site.grant(target);
      await denied(reader.card(ref));
      const fresh=await sign();
      assert.deepEqual(await read(fresh).card(ref),{status:'failed'});
      await site.setMode('standalone');
      await denied(read(fresh).card(ref));
    } finally {await host.close();}
  });
});
console.log('PSina / Smelter / Shnir / Lode Tide passed', JSON.stringify(receipt));
