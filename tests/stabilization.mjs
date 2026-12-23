// Real CLI, scheduler and offline cleanup against disposable loopback services.
import assert from 'node:assert/strict';
import {execFileSync, spawnSync} from 'node:child_process';
import {copyFileSync, existsSync, mkdirSync, readFileSync, renameSync, symlinkSync, utimesSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
import {setup, until} from './harness.mjs';
import {setupLode} from './lode.mjs';

const h = await setup();
const {dir, agentDir, serverDir, serverUrl, cli, bin} = h;
const call = (name, args) => spawnSync(bin(name), args, {cwd:dir, windowsHide:true, encoding:'utf8', timeout:30000});
const command = [process.execPath, '--version'];
const save = (name, data) => writeFileSync(join(serverDir,name), JSON.stringify(data));
const wait = (id, status) => until(() => {
  const r = cli('status',id);
  return r.status === status && r;
});
let depot;
try {
  depot = await setupLode(join(dir,'depot'));
  Object.assign(process.env,depot.env);
  const repo = join(dir,'git');
  mkdirSync(repo);
  const git = (...args) => execFileSync('git', ['-c','user.name=CI','-c','user.email=test@example.invalid',
    '-c','commit.gpgsign=false',...args], {cwd:repo,windowsHide:true});
  git('init','-b','main');
  git('commit','--allow-empty','-m','test');
  const projects = [];
  function register(name, jobs, sources=[]) {
    const file = name+'.yml';
    save(file,{version:1,jobs,sources});
    projects.push({name,file});
  }
  register('demo',{build:{command}});
  copyFileSync(join(import.meta.dirname,'../examples/smelter.yml'),join(serverDir,'demo.yml'));
  for(const [name,kind,url] of [
    ['git','git',repo], ['lode','lode',depot.url],
    ['badgit','git',join(dir,'private-marker')], ['badlode','lode',depot.url+'missing'],
  ]) register(name,{build:{command}},[{kind,url,path:'src'}]);
  const check = (args, status) => {
    const r = call('smelter',['--data-dir',serverDir,'--json','check-projects',...args]);
    assert.doesNotMatch(r.stdout+r.stderr,/private-marker/);
    assert.equal(r.status,status,r.stdout+r.stderr);
    const doc = JSON.parse(r.stdout);
    assert.equal(doc.ok,status===0);
    return Object.fromEntries(doc.projects.map(p=>[p.project,p.issue]));
  };
  save('projects.json',{projects});
  check([],0);
  save('projects.json',{projects:projects.slice(0,3)});
  check(['--resolve'],0);
  register('absent',{x:{command,needs:['other']}});
  register('cycle',{x:{command,needs:['y']},y:{command,needs:['x']}});
  register('publish',{x:{command,publish:true}});
  register('broken',{});
  writeFileSync(join(serverDir,'broken.yml'),'version: 1\njobs: [private-marker\n');
  save('projects.json',{projects:[...projects,{name:'missing',file:'private-marker.yml'}]});
  const local = check([],1);
  assert.equal(local.absent.code,'missing_dependency');
  assert.equal(local.cycle.code,'dependency_cycle');
  assert.equal(local.publish.code,'publish_policy');
  assert.equal(local.broken.code,'yaml');
  assert.ok(local.broken.line);
  assert.equal(local.missing.code,'invalid_or_duplicate_file');
  assert.equal(local.badgit,null);
  assert.equal(local.badlode,null);
  const live = check(['--resolve'],1);
  assert.equal(live.badgit.code,'git_resolution');
  assert.equal(live.badlode.code,'lode_resolution');
  save('projects.json',{projects});
  await h.startServer();
  for(const [name,reason] of [['broken',/invalid YAML/],['cycle',/dependency cycle/],
    ['absent',/missing job/],['publish',/publication policy/],['badgit',/source revision/],['badlode',/source revision/]]) {
    const r=call('smelter',['--server',serverUrl,'--data-dir',serverDir,'--role','operator','start',name]);
    assert.equal(r.status,1);
    assert.match(r.stderr,reason);
    assert.match(r.stderr,/administrator/);
    assert.doesNotMatch(r.stderr,/private-marker/);
  }
  assert.deepEqual(cli('pipelines'),[]);
  console.log('Offline checks, explicit Git/Lode resolution and safe server errors passed');

  const submit = (jobs, isolated=false) => {
    save('queue.yml',{version:1,jobs,isolated});
    return cli('pipeline',join(serverDir,'queue.yml')).runs;
  };
  const pending = submit({
    step:{command,requires:{labels:['macos']},timeout_secs:1},
    next:{command,needs:['step'],requires:{labels:['macos']}},
    heavy:{command,requires:{os:'other',tools:{sdk:'7'},gpu:true,memory_mb:1024,disk_mb:999999999}},
  });
  const id = name => pending.find(r=>r.name===name).run_id;
  const queue = () => cli('--role','reader','queue');
  const reason = run => queue().waiting.find(r=>r.run_id===run)?.reasons;
  assert.deepEqual(reason(id('step')),['no_agents']);
  assert.deepEqual(reason(id('next')),['dependencies']);
  const isolated = submit({test:{command}},true)[0].run_id;
  const worker = h.startAgent('', ['--label','win','--memory-mb','512','--label','C:/private-marker']);
  await until(()=>queue().agents.length===1);
  assert.doesNotMatch(JSON.stringify(queue()),/private-marker/);
  assert.deepEqual(reason(id('heavy')),['disk','gpu','memory','os','tools']);
  assert.deepEqual(reason(isolated),['isolation']);
  await until(()=>queue().waiting.find(r=>r.run_id===id('step')).wait_ms>=2400);
  assert.deepEqual(reason(id('step')),['labels']);
  const other=h.startAgent('macos');
  await wait(id('next'),'succeeded');
  assert.equal(reason(id('step')),undefined);
  await h.stop(other);
  await until(()=>queue().agents.length===1);
  const cleanup = (...args) => call('smelter-agent',['--data-dir',agentDir,'cleanup',...args]);
  const inspect = (...args) => {
    const r=cleanup(...args);
    assert.equal(r.status,0,r.stderr);
    return JSON.parse(r.stdout);
  };
  const long=cli('run','--',process.execPath,'-e','console.log("active");setTimeout(()=>{},60000)').run_id;
  await until(()=>cli('logs',long).text.includes('active'));
  const busy=cli('run','--',...command).run_id;
  assert.deepEqual(reason(busy),['busy']);
  assert.ok(queue().agents[0].busy);
  assert.match(cleanup('--keep-last','0','--apply').stderr,/already in use/);
  assert.match(cleanup('--keep-last','0','--max-work-bytes','0','--apply').stderr,/already in use/);
  const lost=(await wait(long,'running')).attempt_id;
  await h.stop(worker);
  await wait(long,'lost');
  console.log('Dependencies, capacities, isolation, slot use, timeout and reconnection passed');

  const restarted=h.startAgent();
  await wait(busy,'succeeded');
  const work=join(agentDir,'work');
  const ids=[], mib=1024*1024;
  for(let i=1;i<=6;i++) {
    const r=cli('run','--',process.execPath,'-e',`require("fs").writeFileSync("blob",Buffer.alloc(${i*mib}))`);
    ids.push((await wait(r.run_id,'succeeded')).attempt_id);
  }
  await h.stop(restarted);
  // Give the six receipts deterministic ordering even on a coarse file system.
  const start=Math.floor(Date.now()/1000);
  ids.forEach((id,i)=>utimesSync(join(agentDir,'work-complete',id),start,start+2*(i+1)));
  const cache=join(agentDir,'cache');
  const trusted=join(cache,'trusted');
  mkdirSync(join(trusted,'repo'),{recursive:true});
  writeFileSync(join(cache,'marker'),'safe');
  const marker='https://private-marker.example/secret-repo';
  writeFileSync(join(trusted,'repo.ready'),marker);
  writeFileSync(join(trusted,'repo','private-marker'),Buffer.alloc(131));
  const baseline=inspect();
  assert.equal(baseline.eligible_bytes,0);
  assert.equal(baseline.measured_bytes,21*mib);
  assert.equal(baseline.work.total_bytes,21*mib);
  assert.equal(baseline.work.protected_bytes,21*mib);
  assert.equal(baseline.cache_trusted.total_bytes,131+Buffer.byteLength(marker));
  assert.equal(baseline.cache_trusted.unknown_entries,0);
  assert.doesNotMatch(JSON.stringify(baseline),/private-marker|secret-repo/);
  assert.ok(Number.isSafeInteger(baseline.volume.available_bytes) && baseline.volume.available_bytes>=0);
  assert.ok(Math.abs(Date.now()-baseline.volume.measured_at_ms)<30000);
  assert.equal(baseline.budget,null);
  assert.notEqual(cleanup('--max-work-bytes','0','--apply').status,0);
  assert.notEqual(cleanup('--keep-last','0','--max-work-bytes','-1').status,0);
  assert.notEqual(cleanup('--keep-last','0','--expect-plan',baseline.plan_id).status,0);
  const budget=(keep,limit)=>['--keep-last',String(keep),'--max-work-bytes',String(limit)];
  const threshold=inspect(...budget(0,21*mib),'--apply');
  assert.equal(threshold.budget.status,'met');
  assert.equal(threshold.work.removed_bytes,0);
  assert.ok(ids.every(id=>existsSync(join(work,id))));
  const blocked=inspect(...budget(2,0));
  assert.equal(blocked.budget.status,'protected');
  assert.equal(blocked.budget.remaining_over_bytes,11*mib);
  assert.equal(blocked.work.protected_bytes,11*mib);
  assert.equal(blocked.eligible_bytes,10*mib);
  assert.equal(blocked.entries.find(e=>e.name===ids[4]).reason,'keep_last');

  const policy=budget(2,19*mib);
  const stale=inspect(...policy,'--dry-run');
  assert.equal(stale.eligible_bytes,3*mib);
  // Even a rename with exactly the same total byte count invalidates the plan.
  renameSync(join(work,ids[0],'blob'),join(work,ids[0],'renamed'));
  assert.match(cleanup(...policy,'--apply','--expect-plan',stale.plan_id).stderr,/plan changed/);
  assert.ok(ids.every(id=>existsSync(join(work,id))));
  const plan=inspect(...policy,'--dry-run');
  assert.equal(plan.budget.remaining_measured_bytes,18*mib);
  assert.equal(plan.budget.remaining_over_bytes,0);
  assert.equal(plan.entries.find(e=>e.name===ids[2]).reason,'within_budget');
  const applied=inspect(...policy,'--apply','--expect-plan',plan.plan_id);
  const chosen=(doc,state)=>doc.entries.filter(e=>e.state===state).map(e=>e.name);
  assert.deepEqual(chosen(plan,'candidate'),chosen(applied,'removed'));
  assert.deepEqual(applied.budget,plan.budget);
  assert.equal(applied.work.removed_bytes,3*mib);
  assert.deepEqual(ids.map(id=>existsSync(join(work,id))),[false,false,true,true,true,true]);
  assert.equal(inspect(...policy,'--apply').eligible_bytes,0);
  assert.equal(inspect().work.total_bytes,18*mib);
  console.log('Work budget, cache size, volume, protected minimum, stale preview and repeat apply passed');

  const [replaced,linked,old,newest]=ids.slice(2);
  renameSync(join(work,replaced),join(work,'saved'));
  mkdirSync(join(work,replaced));
  symlinkSync(cache,join(work,linked,'link'),process.platform==='win32'?'junction':'dir');
  symlinkSync(join(work,'saved'),join(trusted,'private-marker'),process.platform==='win32'?'junction':'dir');
  const partial=inspect(...budget(1,0));
  assert.equal(partial.budget.status,'unknown');
  assert.equal(partial.work.total_bytes,null);
  assert.equal(partial.work.unknown_entries,1);
  assert.equal(partial.work.measured_bytes,14*mib);
  assert.equal(partial.budget.remaining_over_bytes,9*mib);
  assert.equal(partial.cache_trusted.total_bytes,null);
  assert.equal(partial.cache_trusted.unknown_entries,1);
  assert.equal(partial.cache_trusted.measured_bytes,baseline.cache_trusted.total_bytes);
  assert.doesNotMatch(JSON.stringify(partial),/private-marker|secret-repo/);
  assert.notEqual(cleanup('--apply').status,0);
  assert.equal(inspect().eligible_bytes,0);
  const preview=inspect('--dry-run','--keep-last','1');
  assert.equal(preview.dry_run,true);
  const state = name => preview.entries.find(e=>e.name===name).state;
  for(const name of [lost,'saved',replaced]) assert.equal(state(name),'unmanaged_or_incomplete');
  assert.equal(state(linked),'unsafe_or_unreadable');
  assert.equal(state(old),'candidate');
  assert.equal(state(newest),'retained');
  assert.equal(preview.eligible_bytes,5*mib);
  assert.ok(existsSync(join(work,old)));
  inspect('--apply','--keep-last','1');
  assert.ok(!existsSync(join(work,old)));
  assert.ok(existsSync(join(work,newest)));
  const final=inspect(...budget(0,0),'--apply');
  assert.equal(final.work.removed_bytes,6*mib);
  assert.equal(final.budget.status,'unknown');
  assert.equal(final.budget.remaining_over_bytes,3*mib);
  assert.equal(inspect('--apply','--keep-last','0').eligible_bytes,0);
  for(const name of [lost,'saved',replaced,linked]) assert.ok(existsSync(join(work,name)));
  assert.equal(readFileSync(join(cache,'marker'),'utf8'),'safe');
  assert.equal(readFileSync(join(trusted,'repo.ready'),'utf8'),marker);
  console.log('Only completed owned workspaces removed. Lost, replaced, linked and unmanaged directories preserved');
} finally {
  try { await depot?.cleanup(); } finally { await h.cleanup(); }
}
