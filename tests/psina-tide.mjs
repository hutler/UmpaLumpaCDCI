// Shnir 3053f8f852f09fd8af3afb7329cdc748fbb478cc, isolated copy only.
// Run with SHNIR_ROOT pointing to the built checkout, lode/loded on PATH.
// The optional callback runs after Smelter stops but before the disposable
// Lode depot, Tide manifest, server directory and source files are removed.
import assert from 'node:assert/strict';
import {execFileSync, fork} from 'node:child_process';
import {createHash} from 'node:crypto';
import {cpSync, mkdirSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {join, resolve} from 'node:path';
import {testDirectory} from './harness.mjs';
import {cmake} from './fixtures/probe.mjs';

const root=resolve(import.meta.dirname,'..');
const win=process.platform==='win32';
const versions={
  'tide.mjs':'e93193d9d0e15965a0390d5f76ae6eaf86208553fde2129b88ecd0f376cfdeef',
  'pilot.mjs':'808d31083e5b90a42196fcab725958c4dad8fc6c28e37c7c726c3a401930b802',
  'portable-pilot.mjs':'d1ab0261e5e39dd6d3e45a1fb377392d4bafedb6fc1477cfd302ab7f2b55b87b',
  'live.mjs':'24e0a163565c898476f1abeca1fb398be4e1be474d647c1797e6c8a2ab49940b',
};

function prepare(dir, shnir, version) {
  const pilot=join(dir,'target/pilot');
  mkdirSync(join(dir,'tests'));
  for(const name of ['tests/harness.mjs','tests/lode.mjs','examples/scene','Cargo.toml'])
    cpSync(join(root,name),join(pilot,name),{recursive:true});
  for(const name of ['smelter','smelter-agent','smelter-game']) {
    const path='target/debug/'+name+(win?'.exe':'');
    cpSync(join(root,path),join(pilot,path));
  }
  cpSync(join(shnir,'examples/suite.json'),join(dir,'examples/suite.json'));
  if(win) cpSync(join(shnir,'web/node_modules/playwright-core'),
    join(dir,'web/node_modules/playwright-core'),{recursive:true});
  for(const [name,sha] of Object.entries(versions)) {
    let text=readFileSync(join(shnir,'tests',name),'utf8').replaceAll('\r\n','\n');
    assert.equal(createHash('sha256').update(text).digest('hex'),sha,name);
    if(name==='tide.mjs') {
      // Extend the supported version map without weakening Shnir's checks.
      // Keep the child alive until the consumer has finished with the data.
      text=text.replace('assert(versions[pin]',`versions[pin]=${JSON.stringify(version)}\nassert(versions[pin]`)
        .replace('await h.startServer()', 'const server=await h.startServer()')
        .replace("h.startAgent('tide')","const worker=h.startAgent('tide')")
        .replace('}finally{await h.cleanup()',`
          await h.stop(worker)
          await h.stop(server)
          process.send({dir:serverDir})
          await new Promise(resolve=>process.once('disconnect',resolve))
        }finally{await h.cleanup()`);
    } else if(name==='pilot.mjs'||name==='portable-pilot.mjs') {
      // The two crashes have the same package hash but different attempts.
      // Preserve the actual build selected by Shnir, including on Windows
      // where the grouped issue may select the more recent of the two.
      text=text.replace('JSON.stringify({revision:source.revision,file:',
        'JSON.stringify({ci:build.ci,revision:source.revision,file:');
    }
    writeFileSync(join(dir,'tests',name),text,{flag:'wx'});
  }
}

function proof(dir, round) {
  const suite=join(dir,'target',round==='2'?'suite-again':'suite');
  const read=file=>JSON.parse(readFileSync(join(suite,file)));
  const {revision,head}=read('pin.json');
  assert.equal(revision,2);
  assert.equal(head,3);
  const {ci,sha256}=read('evidence.json');
  assert.equal(ci.instance,'lab');
  assert.equal(ci.project,'tide');
  const selected=['one','two'].find(name=>read(name+'/report.json').run_id===ci.run_id);
  assert(selected,'Shnir selected an unknown attempt');
  const report=read(selected+'/report.json');
  assert.equal(ci.attempt_id,report.attempt_id);
  const {pipeline_id,project,runs}=read(selected+'/plan.json');
  assert.equal(project,'tide');
  assert.equal(runs[0].run_id,report.run_id);
  assert.equal(runs[0].attempt_id,report.attempt_id);
  const pkg=read(selected+'/artifacts.json').find(f=>f.path===(win?'scene.exe':'scene'));
  assert.equal(pkg.attempt_id,report.attempt_id);
  assert.equal(pkg.run_id,report.run_id);
  assert.equal(pkg.sha256,report.build.sha256);
  assert.equal(pkg.sha256,sha256);
  return {project,pipeline_id,revision,head,...pkg};
}

export async function runTide(callback) {
  assert(process.env.SHNIR_ROOT,'set SHNIR_ROOT to the built Shnir checkout');
  const shnir=resolve(process.env.SHNIR_ROOT);
  const exe=resolve(process.env.SHNIR_EXE||join(shnir,'target/debug',win?'shnir.exe':'shnir'));
  const run=(cmd,...args)=>execFileSync(cmd,args,{cwd:root,windowsHide:true,encoding:'utf8'}).trim();
  const pin=run('git','rev-parse','HEAD');
  const version=run(join(root,'target/debug',win?'smelter.exe':'smelter'),'--version').split(' ')[1];
  assert.match(pin,/^[a-f0-9]{40}$/);
  assert.match(version,/^\d+\.\d+\.\d+$/);
  assert.equal(run(exe,'--version'),'shnir 1.0.0-rc.1');
  const dir=testDirectory('tide-');
  try {
    prepare(dir,shnir,version);
    const child=fork(join(dir,'tests/tide.mjs'),[],{
      cwd:dir,windowsHide:true,execArgv:[],
      env:{...process.env,CMAKE:process.env.CMAKE||cmake(),SHNIR_EXE:exe,
        SHNIR_TEST_LODE:'1',SHNIR_TEST_SMELTER_PIN:pin},
    });
    const exited=new Promise((resolve,reject)=>{
      child.once('error',reject);
      child.once('exit',(code,signal)=>code===0?resolve():reject(Error('Tide exited '+(signal||code))));
    });
    try {
      const ready=new Promise(resolve=>child.once('message',resolve));
      const msg=await Promise.race([ready,exited]);
      assert(msg?.dir,'Tide did not return server data');
      const evidence=proof(dir,process.env.SHNIR_SUITE_ROUND);
      if(callback) await callback({...evidence,dir:msg.dir});
      return evidence;
    } finally {
      if(child.connected) child.disconnect();
      await exited;
    }
  } finally {
    rmSync(dir,{recursive:true,force:true,maxRetries:5});
  }
}

if(import.meta.main) console.log('Tide evidence',await runTide());
