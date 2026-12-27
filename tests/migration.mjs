// Real version slots and SQLite WAL. Only disposable signatures and local Git.
import assert from 'node:assert/strict';
import {execFileSync, spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {mkdirSync, readFileSync, writeFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {dirname, join, resolve} from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {setup, until} from './harness.mjs';
import {installed} from './fixtures/installed.mjs';

const run=(exe,...args)=>execFileSync(exe,args,{encoding:'utf8',timeout:60000,windowsHide:true,stdio:'pipe'}).trim();
const hash=file=>createHash('sha256').update(readFileSync(file)).digest('hex');
const exe=name=>name+(process.platform==='win32'?'.exe':'');
assert(!process.env.SMELTER_TEST_PUBLIC_KEY,'Run this test separately with ephemeral signing');

async function exercise(baseline, legacy) {
  let installation, candidate, browser, reader;
  const h=await setup(options=>{
    candidate=options.dirBin;
    installation=installed({...options,dirBin:resolve(baseline),upgrade:true});
    return installation;
  });
  const {cli,serverDir,serverUrl,dir}=h;
  const root=dirname(serverDir);
  const data=join(serverDir,'smelter.db');
  const setupExe=join(candidate,exe('smelter-setup'));
  const active=()=>run(setupExe,'path',root);
  const schema=()=>reader.prepare('PRAGMA user_version').get().user_version;
  const doctor=()=>cli('doctor','--listen','127.0.0.1:0').checks.find(c=>c.name==='database');
  try {
    const old=active();
    assert.equal(run(old,'--version'),legacy?'smelter 1.2.2':'smelter 1.3.0');
    let server=await h.startServer();
    await h.stop(server);
    installation.switchVersion(candidate);
    const current=active();
    assert.equal(run(current,'--version'),'smelter 1.4.0');
    assert.equal(doctor().schema,9);
    run(setupExe,'rollback',root);
    assert.equal(active(),old);
    run(setupExe,'rollback',root);
    assert.equal(active(),current);
    const repo=join(dir,'trusted-repo');
    mkdirSync(repo);
    const git=(...args)=>run('git','-C',repo,...args);
    git('init','-b','main');
    writeFileSync(join(repo,'Probe.uproject'),'{}');
    git('add','Probe.uproject');
    git('-c','user.name=Test','-c','user.email=test@example.org','-c','commit.gpgsign=false','commit','-m','test');
    const file=join(serverDir,'probe.yml');
    const save=jobs=>writeFileSync(file,JSON.stringify({version:1,sources:[{kind:'git',url:repo,branch:'main',path:'src'}],jobs}));
    const build={command:['ubt','Probe','Win64','Development','-Project=src/Probe.uproject'],
      accelerator:{provider:'uba',profile:'build',mode:'required'}};
    writeFileSync(join(serverDir,'projects.json'),JSON.stringify({projects:[{name:'probe',file:'probe.yml'}]}));
    save({build:{command:['echo','plain']}});
    const guarded=()=>h.startServer(undefined,['--block-accelerator-migration']);
    server=await guarded();
    const plain=cli('start','probe');
    cli('cancel',plain.runs[0].run_id);
    save({build});
    const preflight=cli('check-projects','--resolve');
    assert.equal(preflight.schema,9);
    assert.equal(preflight.projects[0].requires_schema,10);
    assert.match(preflight.migration_warning,/backup/);
    assert.equal(cli('pipeline',file,'--dry-run').jobs.build.accelerator.mode,'required');
    for (const args of [['--role','operator','start','probe'],['pipeline',file]]) {
      assert.throws(()=>cli(...args),/blocked schema 10 migration/);
    }
    assert.equal(cli('list').length,1);
    await h.stop(server);
    assert.equal(cli('backup','--out',join(dir,'before')).schema,9);
    server=await h.startServer();
    // Keep the connection open so the stopped server has a nonempty WAL.
    reader=new DatabaseSync(data);
    reader.exec('PRAGMA wal_checkpoint(TRUNCATE)');
    assert.equal(schema(),9);
    if(legacy && process.env.SMELTER_CHROME) {
      const {chromium}=createRequire(import.meta.url)('playwright-core');
      browser=await chromium.launch({executablePath:process.env.SMELTER_CHROME,headless:true});
      const page=await browser.newPage({ignoreHTTPSErrors:true});
      page.setDefaultTimeout(12000);
      await page.goto(serverUrl+'/runs/'+plain.runs[0].run_id);
      await page.locator('#token').fill(readFileSync(join(serverDir,'operator.token'),'utf8').trim());
      await page.locator('#token').press('Enter');
      await page.getByRole('button',{name:'+ New run'}).click();
      const button=page.getByRole('button',{name:'Start pipeline'});
      for(const yes of [false,true]) {
        const dialog=page.waitForEvent('dialog');
        const click=button.click();
        const prompt=await dialog;
        assert.match(prompt.message(),/schema 9 backup/);
        assert.equal(schema(),9);
        if(yes) await prompt.accept(); else await prompt.dismiss();
        await click;
      }
      await until(()=>schema()===10);
      await browser.close();
      browser=undefined;
    } else {
      cli('--role','operator','start','probe');
    }
    assert.equal(schema(),10);
    const waiting=cli('queue').waiting;
    assert.equal(waiting.length,1);
    cli('cancel',waiting[0].run_id);
    assert.equal(cli('check-projects').migration_warning,undefined);
    await h.stop(server);
    const state=join(root,'installation.json');
    const wal=data+'-wal';
    const before=[data,wal,state].map(hash);
    assert.equal(readFileSync(data).readUInt32BE(60),9);
    assert.equal(doctor().schema,10);
    if(legacy) {
      const result=spawnSync(setupExe,['rollback',root],{encoding:'utf8',windowsHide:true,timeout:30000});
      assert.equal(result.status,1);
      assert.match(result.stderr,/schema 9 backup/);
      assert.equal(active(),current);
      assert.deepEqual([data,wal,state].map(hash),before);
    } else {
      run(setupExe,'rollback',root);
      assert.equal(active(),old);
      server=await h.startServer(old);
      assert.equal(cli('status',waiting[0].run_id).status,'cancelled');
      await h.stop(server);
      run(setupExe,'rollback',root);
    }
    reader.close();
    reader=undefined;
    assert.equal(cli('backup','--out',join(dir,'after')).schema,10);
    server=await guarded();
    assert.equal(cli('start','probe').runs[0].status,'queued');
    await h.stop(server);
    // The external 1.2.2 adapter also used schema 10 for managed mode.
    // A marker in the WAL alone must override apparent UBA compatibility.
    reader=new DatabaseSync(data);
    reader.exec(`PRAGMA wal_checkpoint(TRUNCATE);
      CREATE TABLE psina_state(id INTEGER PRIMARY KEY,installation TEXT,mode TEXT,pilot TEXT);
      INSERT INTO psina_state VALUES(1,'test','managed','[]');
      CREATE TABLE psina_links(local_id TEXT);
      CREATE TABLE psina_jobs(request_id TEXT)`);
    assert.equal(readFileSync(data).readUInt32BE(60),10);
    const linked=[data,wal,state].map(hash);
    const refuse=(bin,...args)=>{
      const result=spawnSync(bin,args,{encoding:'utf8',windowsHide:true,timeout:5000});
      assert.equal(result.status,1,result.stderr);
      assert.match(result.stderr,/PSina/);
      assert.deepEqual([data,wal,state].map(hash),linked);
    };
    refuse(setupExe,'rollback',root);
    refuse(current,'--data-dir',serverDir,'serve','--listen','127.0.0.1:0');
    refuse(current,'psina-stdio',serverDir);
    refuse(current,'--data-dir',serverDir,'backup','--out',join(dir,'legacy-backup'));
    refuse(current,'--data-dir',serverDir,'rotate-tokens','--confirm');
    refuse(current,'--data-dir',serverDir,'artifact-storage');
    assert.equal(active(),current);
    reader.close();
    reader=undefined;
    console.log('Migration guard, backup and rollback passed with',run(old,'--version'));
  } finally {
    reader?.close();
    await browser?.close();
    await h.cleanup();
  }
}

await exercise(process.env.SMELTER_M9_FROM,true);
await exercise(process.env.SMELTER_V130,false);
