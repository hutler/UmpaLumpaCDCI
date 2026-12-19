// Start with an unmodified 1.1.0 installation when supplied by CI. The
// scheduler still needs every pin, but run history must not contain Hello.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {join, resolve} from 'node:path';
import {setup, until} from './harness.mjs';

const h = await setup();
const {bin, cli, dir, serverDir, serverUrl, agentDir} = h;
const baseline = process.env.SMELTER_UPGRADE_FROM;
const previous = name => baseline
  ? resolve(baseline, name + (process.platform === 'win32' ? '.exe' : '')) : bin(name);
const exec = (file, args, input) => execFileSync(file, args, {input, encoding:'utf8', windowsHide:true, timeout:30000});
const reader = (...args) => cli('--role','reader',...args);
function mcp(run_id) {
  const requests = [
    {method:'initialize',params:{protocolVersion:'2025-11-25',capabilities:{},clientInfo:{name:'history',version:'1'}}},
    {method:'notifications/initialized'},
    ...['get_run','list_runs'].map(name=>({method:'tools/call',params:{name,arguments:name==='get_run'?{run_id}:{}}})),
  ];
  const input = requests.map((r,id)=>JSON.stringify({jsonrpc:'2.0',...r,...(id===1?{}:{id})})).join('\n')+'\n';
  const output = exec(bin('smelter'),['--server',serverUrl,'--data-dir',serverDir,'--role','reader','mcp'],input);
  const replies=output.trim().split('\n').slice(1).map(line=>JSON.parse(line).result);
  assert.equal(replies.length,2);
  return replies.map(r=>JSON.parse(r.content[0].text));
}
async function submit() {
  const id = cli('run','--',process.execPath,'--version').run_id;
  return until(()=>{const run=reader('status',id);return run.status==='succeeded' && run});
}
try {
  const server=previous('smelter');
  if (baseline) assert.equal(exec(server,['--version']).trim(),'smelter 1.1.0');
  for (let i=0;i<3;i++) {
    const pkg=JSON.parse(exec(process.execPath,['sdk/package.mjs','step','history.private','1.0.'+i,
      'sdk/examples/step.js',join(dir,'pkg'+i)]));
    exec(server,['--data-dir',agentDir,'extension',i?'update':'install','--manifest',pkg.manifest,
      '--module',pkg.module,'--sha256',pkg.sha256,'--confirm']);
  }
  const initial=await h.startServer(server);
  let agent=h.startAgent(undefined,[],previous('smelter-agent'));
  const original=await submit();
  if (baseline) {
    assert.equal(original.capabilities.extensions.length,3);
    await h.stop(agent);
    await h.stop(initial);
    await h.startServer();
    agent=h.startAgent(undefined,[],previous('smelter-agent'));
    const mixed=await submit();
    assert.equal(mixed.agent_id,original.agent_id);
    await h.stop(agent);
    h.startAgent();
  }
  const current=await submit();
  const saved=reader('status',original.run_id);
  const output=[saved,current,reader('list'),reader('list','--limit','10'),...mcp(saved.run_id)];
  for(const entry of output) {
    assert.match(JSON.stringify(entry),/run_id/);
    assert.doesNotMatch(JSON.stringify(entry),/history\.private|extension_wire|extension_registry|"extensions"/);
  }
  assert.equal(saved.agent_id,original.agent_id);
  assert.equal(saved.capabilities.os,original.capabilities.os);
  console.log('Reader status, export, paged history and MCP passed, baseline:',Boolean(baseline));
} finally {
  await h.cleanup();
}
