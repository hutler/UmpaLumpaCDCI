// Optional real-engine test. Run only on an archive you built with m4-unreal.ps1.
import {setup,until} from './harness.mjs';
import {readFileSync,writeFileSync,createReadStream} from 'node:fs';
import {join,resolve} from 'node:path';
import {createHash} from 'node:crypto';
import assert from 'node:assert/strict';

const root=resolve(import.meta.dirname,'../target/m4-ue');
const archive=join(root,'Probe.zip');
const info=JSON.parse(readFileSync(join(root,'Build.version'),'utf8').replace(/^\uFEFF/,''));
const engine='Unreal '+[info.MajorVersion,info.MinorVersion,info.PatchVersion].join('.');
const digest=createHash('sha256');
for await (const chunk of createReadStream(archive)) digest.update(chunk);
const sha256=digest.digest('hex');
const h=await setup();
try {
  const plan={
    assets:[{path:archive,sha256}],
    build:[[process.execPath,'-e','require("node:fs").copyFileSync(process.argv[1],"Probe.zip")',archive],
      ['tar','-xf','Probe.zip']],
    game:['./Engine/Binaries/Win64/UnrealGame.exe','../../../Probe/Probe.uproject',
      '-unattended','-nosound','-nosplash','-RenderOffscreen','-d3d11','-benchmark','-benchmarkseconds=3',
      '-fps=30','-stdout','-FullStdOutLogOutput'],
    package:'Probe.zip',engine,compiler:'UE installed build CL '+info.Changelist,
    sdk:'Win64 Development (prebuilt)',timeout_secs:100,scene:'/Engine/Maps/Entry',camera:'default',
    time_ms:3000,seed:0,settings:'DX11 offscreen smoke',warmup:0
  };
  const manifest=join(h.dir,'manifest.json');
  writeFileSync(manifest,JSON.stringify(plan));
  const file=join(h.dir,'probe.yml');
  writeFileSync(file,JSON.stringify({version:1,jobs:{probe:{
    command:[h.bin('smelter-game'),manifest],timeout_secs:300,
    artifacts:['game.jsonl','junit.xml','Probe.zip']
  }}}));
  await h.startServer();
  h.startAgent('unreal');
  const id=h.cli('pipeline',file).runs[0].run_id;
  const run=await until(()=>{
    const r=h.cli('status',id);
    return ['failed','succeeded','lost'].includes(r.status)&&r;
  },330000);
  const logs=h.cli('logs',id).text;
  console.log(logs.split('\n').filter(l=>/LogLoad:.*(Entry|Took)|Engine Version:|Chosen D3D|Driver Version:|LogExit:|smelter-game:/.test(l)).slice(-20).join('\n'));
  assert.equal(run.status,'succeeded',JSON.stringify(run)+'\n'+logs.slice(-1400));
  assert.match(logs,/LogLoad:.*Entry/);
  assert.match(logs,/LogExit:.*(exiting|shut down|exit)/i);
  const report=h.cli('game',id);
  assert.equal(report.build.sha256,sha256);
  assert.equal(report.verdict,'passed');
  assert.equal(report.junit.passed,1);
  console.log(engine,'packaged game verified',report.build.size,sha256);
} finally { await h.cleanup(); }
