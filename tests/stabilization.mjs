// Real CLI, scheduler and offline cleanup against disposable loopback services.
import assert from 'node:assert/strict';
import {execFileSync, spawnSync} from 'node:child_process';
import {copyFileSync, existsSync, mkdirSync, readFileSync, renameSync, symlinkSync, writeFileSync} from 'node:fs';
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
  const lost=(await wait(long,'running')).attempt_id;
  await h.stop(worker);
  await wait(long,'lost');
  console.log('Dependencies, capacities, isolation, slot use, timeout and reconnection passed');

  const restarted=h.startAgent();
  await wait(busy,'succeeded');
  const work=join(agentDir,'work');
  const ids=[];
  for(let i=0;i<4;i++) {
    const r=cli('run','--',process.execPath,'-e','require("fs").writeFileSync("blob",Buffer.alloc(1048576))');
    ids.push((await wait(r.run_id,'succeeded')).attempt_id);
  }
  await h.stop(restarted);
  const [replaced,linked,old,newest]=ids;
  const cache=join(agentDir,'cache');
  mkdirSync(cache,{recursive:true});
  writeFileSync(join(cache,'marker'),'safe');
  renameSync(join(work,replaced),join(work,'saved'));
  mkdirSync(join(work,replaced));
  symlinkSync(cache,join(work,linked,'link'),process.platform==='win32'?'junction':'dir');
  assert.notEqual(cleanup('--apply').status,0);
  assert.equal(inspect().eligible_bytes,0);
  const preview=inspect('--dry-run','--keep-last','1');
  assert.equal(preview.dry_run,true);
  const state = name => preview.entries.find(e=>e.name===name).state;
  for(const name of [lost,'saved',replaced]) assert.equal(state(name),'unmanaged_or_incomplete');
  assert.equal(state(linked),'unsafe_or_unreadable');
  assert.equal(state(old),'candidate');
  assert.equal(state(newest),'retained');
  assert.equal(preview.eligible_bytes,1048576);
  assert.ok(existsSync(join(work,old)));
  inspect('--apply','--keep-last','1');
  assert.ok(!existsSync(join(work,old)));
  assert.ok(existsSync(join(work,newest)));
  inspect('--apply','--keep-last','0');
  assert.equal(inspect('--apply','--keep-last','0').eligible_bytes,0);
  for(const name of [lost,'saved',replaced,linked]) assert.ok(existsSync(join(work,name)));
  assert.equal(readFileSync(join(cache,'marker'),'utf8'),'safe');
  console.log('Only completed owned workspaces removed. Lost, replaced, linked and unmanaged directories preserved');
} finally {
  try { await depot?.cleanup(); } finally { await h.cleanup(); }
}
