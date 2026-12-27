import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {resolve,join} from 'node:path';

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
console.log('PSina offline profile, reference validation and redacted errors passed');
