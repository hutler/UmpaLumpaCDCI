// CLI preflight, not job time. Use a single-project data root per harness.
import assert from 'node:assert/strict';
import {execFileSync,spawnSync} from 'node:child_process';
import {writeFileSync} from 'node:fs';
import {join} from 'node:path';
import {registry} from './fixtures/registry.mjs';
import {setup} from './harness.mjs';

const h=await setup();
const {serverDir,bin}=h;
const save=(name,body)=>writeFileSync(join(serverDir,name),body);
const args=['--data-dir',serverDir,'--json','check-projects','--resolve'];
const env={...process.env,SMELTER_BENCH_REGISTRY:'1'};
const run=(reads,ok=true)=>{
  const t=performance.now();
  const result=spawnSync(bin('smelter'),args,{env,timeout:15000,windowsHide:true,encoding:'utf8'});
  const ms=performance.now()-t;
  assert.ifError(result.error);
  assert.equal(result.status,ok?0:1,result.stdout+result.stderr);
  assert.equal(JSON.parse(result.stdout).ok,ok);
  assert.match(result.stderr,new RegExp('^registry_reads='+reads+'$','m'));
  return ms;
};

// Measure memory separately from the wall-clock series. The Windows counter
// is its process high-water mark, sampled while the process is still alive.
function peakKB() {
  if(process.platform==='linux') {
    const r=spawnSync('/usr/bin/time',['-f','%M',bin('smelter'),...args],{encoding:'utf8',timeout:15000});
    assert.equal(r.status,0,r.stderr);
    return Number(r.stderr.trim());
  }
  const script=`
    $ErrorActionPreference='Stop'
    $p=[Diagnostics.Process]::new()
    $p.StartInfo.FileName=$env:BENCH_BIN
    $p.StartInfo.UseShellExecute=$false
    $p.StartInfo.RedirectStandardOutput=$true
    $p.StartInfo.CreateNoWindow=$true
    $p.StartInfo.Arguments='--data-dir "'+$env:BENCH_DATA+'" --json check-projects --resolve'
    $max=0
    foreach($i in 1..3) {
      [void]$p.Start()
      while(!$p.HasExited) {
        $p.Refresh()
        try { $max=[Math]::Max([long]$max,$p.PeakWorkingSet64) }
        catch [InvalidOperationException] {break}
      }
      if($p.ExitCode -ne 0){throw 'check-projects failed'}
    }
    [Math]::Ceiling($max/1024)`;
  return Number(execFileSync('powershell.exe',['-NoProfile','-NonInteractive','-Command',script],{
    env:{...process.env,BENCH_BIN:bin('smelter'),BENCH_DATA:serverDir},encoding:'utf8',windowsHide:true,timeout:30000,
  }));
}

try {
  save('projects.json',JSON.stringify({projects:[{name:'demo',file:'demo.yml'}]}));
  for (const versions of [1,32]) {
    const contents=registry('report',versions,60000);
    for (const jobs of [1,16,48,0]) {
      const entries=Array.from({length:jobs||48},(_,i)=>['build'+i,{
        command:['node','--version'],artifacts:['report.txt'],
        report:jobs ? {extension:'example.report',artifact:'report.txt'} : undefined,
      }]);
      save('demo.yml',JSON.stringify({version:1,jobs:Object.fromEntries(entries)}));
      save('extensions.json',contents);
      const reads=jobs?1:0;
      run(reads);
      const ms=Array.from({length:21},()=>run(reads)).sort((a,b)=>a-b);
      const peak=peakKB();
      assert.ok(peak>0);
      console.log('M8_REGISTRY '+JSON.stringify({os:process.platform,versions,bytes:Buffer.byteLength(contents),
        jobs:jobs||48,reports:jobs,reads,p50ms:+ms[10].toFixed(2),p95ms:+ms[19].toFixed(2),peakKB:peak}));
      save('extensions.json','invalid');
      run(reads,!jobs);
    }
  }
} finally { await h.cleanup(); }
