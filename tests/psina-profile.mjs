import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {resolve,join} from 'node:path';
import {mkdtempSync,readFileSync,readdirSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';

const docs=resolve(import.meta.dirname,'../docs/integrations');
const bin=resolve(import.meta.dirname,'../target/debug',process.platform==='win32'?'smelter.exe':'smelter');
function check(link,expected,profile='psina-profile.json') {
  // No server IP, login, tokens or access to the project are required.
  const args=['--json','integration-check','--profile',join(docs,profile)];
  if (link) args.push('--link',join(docs,link));
  const result=spawnSync(bin,args,{encoding:'utf8',windowsHide:true,timeout:10000});
  assert.equal(result.status,expected?1:0,result.stderr+result.stdout);
  const report=JSON.parse(result.stdout);
  assert.equal(report.authorization,'not_checked');
  assert.equal(report.online,false);
  assert.equal(report.ok,!expected);
  assert.equal(report.error,expected);
  assert(!result.stdout.includes(docs));
  assert.equal(result.stderr,'');
}
check();
for (const name of ['build-card','channel-package','source-shelf']) check(name+'.json');
check('invalid-head.json','invalid_link');
check('unmapped-card.json','unmapped');
check('missing','link_unreadable');
check(null,'profile_unreadable','missing');
check(null,'invalid_profile','build-card.json');
const temp=mkdtempSync(join(tmpdir(),'smelter-bindings-'));
try {
  const dir=join(temp,'projects.json'), plan=join(temp,'plan.json'), profile=join(temp,'profile.json');
  const sample=f=>JSON.parse(readFileSync(join(docs,f),'utf8'));
  const cfg=sample('psina-profile.json'), proposal=sample('bindings.json');
  const [a]=proposal.bindings;
  const names=['Tide','Other','_dev','A'.repeat(96),'B'.repeat(97)];
  const save=(p,v)=>writeFileSync(p,JSON.stringify(v));
  save(dir,{projects:names.map((name,i)=>({name,file:i+'.yml'}))});
  for(const i of names.keys()) save(join(temp,i+'.yml'),{version:1,jobs:{build:{command:[process.execPath,'--version']}}});
  const run=(...args)=>spawnSync(bin,['--data-dir',temp,'--json',...args],{encoding:'utf8',windowsHide:true,timeout:10000});
  const standalone=run('check-projects');
  assert.equal(standalone.status,0,standalone.stderr+standalone.stdout);
  const initial=readdirSync(temp).sort();
  const verify=(expected,...items)=>{
    save(profile,cfg);
    save(plan,{...proposal,bindings:items});
    const result=run('integration-check','--profile',profile,'--bindings',plan);
    assert.equal(result.status,expected?1:0,result.stderr+result.stdout);
    const report=JSON.parse(result.stdout);
    assert.equal(report.error,expected);
    if(expected) assert(report.hint);
    assert.equal(report.bindings_supplied,true);
    assert.equal(report.authorization,'not_checked');
    assert.equal(report.online,false);
    assert.equal(result.stderr,'');
    assert(!result.stdout.includes(a.subject_ref) && !result.stdout.includes(temp));
  };
  verify(undefined,a);
  const projects=cfg.installations[0].projects;
  projects.push({project_id:'other',local_project:'Other'});
  verify(undefined,a,a);
  const b={...a,project_id:'other'};
  verify('binding_conflict',a,b);
  verify('binding_conflict',a,{...b,local_id:'different'});
  verify('binding_conflict',a,{...b,subject_ref:'different'});
  verify(undefined,a,{...b,local_id:'second',subject_ref:'different'});
  verify('unmapped',{...a,project_id:'Tide'});
  verify('invalid_bindings',{...a,token:'ignored'});
  verify('invalid_bindings');
  for (const [name,error] of [['tide','unregistered_project'],[names[2],'unsupported_project_name'],
      [names[3],undefined],[names[4],'unsupported_project_name']]) {
    projects[0].local_project=name;
    verify(error,a);
  }
  assert.deepEqual(readdirSync(temp).sort(),[...initial,'plan.json','profile.json'].sort());
} finally {rmSync(temp,{recursive:true,force:true});}
console.log('PSina offline profile, reference validation and redacted errors passed');
