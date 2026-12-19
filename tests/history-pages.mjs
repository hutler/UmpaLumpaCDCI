// Compare the HTTP arrays consumed through the CLI and the stdio MCP tools.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {randomUUID} from 'node:crypto';
import {writeFileSync} from 'node:fs';
import {join} from 'node:path';
import {setup} from './harness.mjs';

const h=await setup();
const {bin,cli,serverDir,serverUrl}=h;
function mcp(name,args) {
  const calls=[{method:'initialize',params:{}},{method:'tools/call',params:{name,arguments:args}}];
  const input=calls.map((msg,id)=>JSON.stringify({jsonrpc:'2.0',id,...msg})).join('\n')+'\n';
  const p=spawnSync(bin('smelter'),['--server',serverUrl,'--data-dir',serverDir,'--role','reader','mcp'],
    {input,encoding:'utf8',timeout:20000,windowsHide:true});
  assert.equal(p.status,0,p.stderr);
  const reply=JSON.parse(p.stdout.trim().split('\n').at(-1));
  assert.equal(reply.result.isError,false);
  return JSON.parse(reply.result.content[0].text);
}
try {
  const projects=['a','b'].map(name=>({name,file:name+'.yml'}));
  for (const project of projects) writeFileSync(join(serverDir,project.file),
    JSON.stringify({version:1,jobs:{one:{command:[process.execPath,'-v']},two:{command:[process.execPath,'-v'],needs:['one']}}}));
  writeFileSync(join(serverDir,'projects.json'),JSON.stringify({projects}));
  await h.startServer();
  const start=name=>cli('--role','operator','start',name);
  const a=[start('a'), start('a')];
  start('b');
  a.push(start('a'));
  const all=cli('pipelines');
  const runs=cli('list');
  assert.deepEqual(cli('pipelines','--all'),all);
  assert.deepEqual(cli('list','--all'),runs);
  assert.deepEqual(cli('pipelines','--project','a','--all').map(p=>p.pipeline_id),a.reverse().map(p=>p.pipeline_id));
  assert.deepEqual(cli('pipelines','--limit','2','--project','a'),mcp('list_pipelines',{limit:2,project:'a'}));
  const recent=cli('list','--limit','3');
  assert.deepEqual(recent,runs.slice(0,3));
  assert.deepEqual(recent,mcp('list_runs',{limit:3}));
  const plans=cli('pipelines','--limit','2');
  assert.deepEqual(plans,all.slice(0,2));
  start('b');
  start('b');
  const cut=plans.at(-1).pipeline_id;
  assert.deepEqual(cli('pipelines','--limit','2','--before',cut),all.slice(2));
  assert.deepEqual(mcp('list_pipelines',{before:cut}),all.slice(2));
  assert.deepEqual(cli('pipelines','--project','a','--limit','1','--before',cut),[]);
  assert.deepEqual(cli('pipelines','--project','a','--before',a[1].pipeline_id),all.slice(-1));
  assert.deepEqual(cli('list','--limit','9','--before',recent.at(-1).run_id),runs.slice(3));
  assert.deepEqual(mcp('list_runs',{before:recent.at(-1).run_id}),runs.slice(3));
  for(const name of ['pipelines','list']) {
    assert.deepEqual(cli(name,'--before',randomUUID()),[]);
    for (const n of ['0','1001']) assert.throws(()=>cli(name,'--limit',n));
    assert.throws(()=>cli(name,'--limit','1','--all'));
  }
  assert.deepEqual(cli('channels','a','--limit','5'),[]);
  console.log('History arrays, explicit export, project isolation, MCP, concurrent inserts and unknown cursors passed');
} finally { await h.cleanup(); }
