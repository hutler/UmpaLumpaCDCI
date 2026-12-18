// Matched Windows experiments. Use the same binary and host, alternate
// which path goes first in each pair and start a fresh test DB every time.
import {execFileSync} from 'node:child_process';
import {join} from 'node:path';
import assert from 'node:assert/strict';

const script=join(import.meta.dirname,'load.mjs');
for (const [index,mode] of ['reader','tail','tail','reader','reader','tail','tail','reader'].entries()) {
  const output=execFileSync(process.execPath,[script,...process.argv.slice(2)],{
    env:{...process.env,SMELTER_BENCH_LOG_LOOKUP:mode},
    encoding:'utf8',windowsHide:true,timeout:240000,maxBuffer:4*1024*1024,
  });
  const line=output.split(/\r?\n/).find(s=>s.startsWith('M6_LOAD '));
  assert.ok(line,'missing load result');
  const result=JSON.parse(line.slice(8));
  assert.equal(result.trace.lookupMode,mode,'build with --features smelter/log-timing');
  assert.equal(result.trace.tailHits,mode==='tail'?result.trace.polls.requestMs.n:0,
    'every offset in this small fixture must fit the enabled tail buffer');
  assert.ok(result.trace.lines.appendMs?.n>0,'no correlated flushes');
  console.log('LOG_SAMPLE '+JSON.stringify({iteration:index+1,mode,...result}));
}
