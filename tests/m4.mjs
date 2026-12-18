// Real C++ scene; software reference on CI, optional Direct3D timestamp checks on Windows.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {chmodSync,readFileSync,writeFileSync} from 'node:fs';
import {join,resolve} from 'node:path';
import {setup,until} from './harness.mjs';
import {cmake} from './fixtures/probe.mjs';

const windows = process.platform === 'win32';
const hardware = process.env.SMELTER_TEST_GPU === '1';
const source = resolve(process.env.SMELTER_SCENE || join(import.meta.dirname,'../examples/scene'));
const sha = data => createHash('sha256').update(data).digest('hex');
const exe = windows ? 'scene.exe' : 'scene';
const tool = cmake();
const h = await setup();
const {cli,serverDir,dir,bin} = h;
const saved = join(dir,exe);
const json = (file,data) => writeFileSync(file,JSON.stringify(data));
const artifacts = [exe,'game.jsonl','junit.xml','screen.png','crash.dmp'];
const config = join(serverDir,'tide.yml');
const manifest = join(dir,'test.json');
let base;

function mcp(id) {
  const commands=[
    {method:'initialize',params:{protocolVersion:'2025-11-25',capabilities:{},clientInfo:{name:'Tide',version:'1'}}},
    {method:'notifications/initialized'},
    {method:'tools/call',params:{name:'get_game_report',arguments:{run_id:id}}},
  ];
  const input=commands.map((c,i)=>JSON.stringify({jsonrpc:'2.0',...c,...(i===1?{}:{id:i})})).join('\n')+'\n';
  const lines=execFileSync(bin('smelter'),['--data-dir',serverDir,'--server',h.serverUrl,'mcp'],
    {input,encoding:'utf8',timeout:15000,windowsHide:true}).trim().split('\n');
  return JSON.parse(JSON.parse(lines.at(-1)).result.content[0].text);
}

async function submit(command) {
  json(config,{version:1,jobs:{tide:{command,artifacts,timeout_secs:180}}});
  const id=cli('start','tide').runs[0].run_id;
  const r=await until(()=>{
    const run=cli('status',id);
    return ['failed','succeeded','lost'].includes(run.status) && run;
  },200000);
  return r;
}

async function scene(mode) {
  const gpu = hardware && mode !== 'other';
  const compile = !base;
  const test = {
    engine:'Tide 1.0',scene:'Cove',camera:'harbor',seed:42,time_ms:1000,settings:'640x360',warmup:5,
    assets:[{path:join(source,'tide.hlsl'),sha256:sha(readFileSync(join(source,'tide.hlsl')))}],
    ...(compile ? {
      build:[[tool,'-S',source,'-B','out','-DCMAKE_BUILD_TYPE=Release'],[tool,'--build','out','--config','Release']],
      toolchain_file:'out/toolchain.json',shaders:[['./'+exe,'shaders']]
    } : {
      build:[[process.execPath,'-e','require("node:fs").copyFileSync(process.argv[1],process.argv[2])',saved,exe]],
      compiler:base.build.compiler,sdk:base.build.sdk,
    }),
    game:['./'+exe,mode,gpu?'gpu':'cpu'],package:exe,timeout_secs:mode==='timeout'?1:25,
    gpu:'software',driver:mode==='other'?'other software':'software',
    max_diff:0.001,max_bytes:mode==='budget'?1:32*1024*1024,
    ...(gpu && {max_frame_ms:mode==='slow'?0.000001:1000}),
  };
  json(manifest,test);
  const r=await submit([bin('smelter-game'),manifest]);
  const id=r.run_id;
  const ok=['pass','same','other'].includes(mode);
  const log=()=>cli('logs',id).text.slice(-1800);
  if(r.status!==(ok?'succeeded':'failed')) assert.fail(JSON.stringify(r)+'\n'+log());
  let report;
  try {report=cli('--role','reader','game',id);}
  catch(e){throw Error(mode+' '+r.reason+'\n'+log(),{cause:e});}
  const files=cli('artifacts',id);
  for(const name of [exe,'game.jsonl','junit.xml']) {
    assert.equal(files.find(f=>f.path===name)?.attempt_id,report.attempt_id,name);
  }
  assert.equal(report.build.sha256,files.find(f=>f.path===exe).sha256);
  assert.equal(report.run_id,id);
  assert.equal(report.verdict,ok?'passed':'failed');
  assert.equal(report.result.status,['timeout','crash'].includes(mode)?mode:'passed');
  if(compile){
    cli('download',id,exe,'--out',saved);
    assert.equal(report.build.sha256,sha(readFileSync(saved)));
    if (!windows) chmodSync(saved,0o700);
    assert.equal(report.baseline,null);
    assert.match(report.comparison_reason,/no previous/);
    assert.deepEqual(mcp(id),report);
    console.log(report.build);
  } else assert.equal(report.build.sha256,base.build.sha256);

  if(mode==='timeout'||mode==='crash'){
    assert.equal(report.junit.failed,1);
    if(windows && mode==='crash'){
      const dump=join(dir,'captured.dmp');
      cli('download',id,'crash.dmp','--out',dump);
      const bytes=readFileSync(dump);
      assert.equal(bytes.subarray(0,4).toString(),'MDMP');
      assert.equal(sha(bytes),report.dump.sha256);
    }
  } else {
    assert.equal(report.junit.passed,1);
    assert.equal(report.performance.warmup,5);
    assert.equal(report.performance.samples,15);
    assert.equal(report.performance.comparable,gpu);
    assert.equal(report.screenshot.width,640);
    if(mode==='other'){
      assert.equal(report.baseline,null);
      assert.equal(report.performance.delta_ms,null);
      assert.match(report.comparison_reason,/GPU/);
    } else if(!compile){
      assert.equal(report.baseline.run_id,base.run_id);
      assert.equal(report.baseline.sha256,report.build.sha256);
      assert.equal(report.visual.diff>0,mode==='visual');
      assert.equal(typeof report.performance.delta_ms==='number',gpu);
    }
  }
  if(mode==='visual') {
    assert.match(report.violations.join(),/max_diff/);
    assert.equal(report.visual.changed_pixels,1926);
    assert.ok(report.visual.focus_x > 0.28 && report.visual.focus_x < 0.38);
  }
  if(mode==='budget') assert.match(report.violations.join(),/max_bytes/);
  if(mode==='slow') assert.match(report.violations.join(),/max_frame_ms/);
  console.log(mode,report.verdict,report.violations,report.visual?.changed_pixels,report.performance.median_ms);
  return report;
}

// Standalone engine, independent of the supervisor's writer.
async function custom(bad) {
  const events=[
    {event:'build',...Object.fromEntries(Object.entries(base.build).filter(([k])=>k!=='size')),
      engine:'SDK example',sha256:bad?'0'.repeat(64):base.build.sha256},
    {event:'scene',...base.scene,scene:'SDK contract'},
    {event:'result',status:'passed'}
  ];
  const script='const fs=require("node:fs");fs.copyFileSync(process.argv[1],process.argv[2]);'+
    'fs.writeFileSync("game.jsonl",process.argv[3]);fs.writeFileSync("junit.xml",process.argv[4])';
  const r=await submit([process.execPath,'-e',script,saved,exe,events.map(e=>JSON.stringify(e)).join('\n')+'\n',
    '<testsuites><testsuite tests="1"><testcase name="sdk"/></testsuite></testsuites>']);
  if(bad){
    assert.equal(r.status,'failed');
    assert.match(r.reason,/invalid game report/);
    assert.throws(()=>cli('game',r.run_id),e=>/422/.test(e.stderr));
  } else {
    assert.equal(r.status,'succeeded',r.reason);
    assert.equal(cli('game',r.run_id).build.engine,'SDK example');
  }
}
try {
  json(join(serverDir,'projects.json'),{projects:[{name:'tide',file:'tide.yml'}]});
  json(config,{version:1,jobs:{tide:{command:[process.execPath,'-v']}}});
  let server=await h.startServer();
  h.startAgent('tide',hardware?['--gpu']:[]);
  base=await scene('pass');
  await scene('timeout');
  await scene('crash');
  const visual=await scene('visual');
  await scene('budget');
  if(hardware) await scene('slow');
  await scene('other');
  await scene('same');
  await custom(false);
  await custom(true);
  await h.stop(server);
  server=await h.startServer();
  assert.deepEqual(cli('game',visual.run_id),visual);
  console.log('Verified Tide, custom engine, mismatched digest rejection and immutable comparison after restart');
} finally { await h.cleanup(); }
