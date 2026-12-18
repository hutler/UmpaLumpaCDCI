import {execFileSync} from 'node:child_process';
import {copyFileSync,mkdirSync,readFileSync} from 'node:fs';
import {join,resolve} from 'node:path';
import {createHash} from 'node:crypto';
import assert from 'node:assert/strict';

// CI signs disposable local builds. For packaged releases use independently
// supplied trust values and the actual manifest and signature from the archive.
export function installed({dir,dirBin,file}) {
  const call=(exe,...args)=>execFileSync(exe,args,{encoding:'utf8',windowsHide:true,timeout:60000}).trim();
  const setup=file('smelter-setup');
  let source=dirBin;
  let key=process.env.SMELTER_TEST_PUBLIC_KEY;
  if(key){
    const hash=createHash('sha256').update(readFileSync(join(source,setup))).digest('hex');
    assert.equal(hash,process.env.SMELTER_TEST_SETUP_SHA256?.toLowerCase());
  } else {
    source=join(dir,'package');
    mkdirSync(source);
    for (const name of ['smelter','smelter-agent','smelter-game','smelter-setup'])
      copyFileSync(join(dirBin,file(name)),join(source,file(name)));
    const signer=resolve(import.meta.dirname,'../../scripts/sign-release.mjs');
    const secret=join(dir,'temporary.key');
    key=call(process.execPath,signer,'keygen',secret).split(' ').at(-1);
    call(process.execPath,signer,'sign',secret,source);
  }
  const begin=performance.now();
  function install(name,component) {
    const root=join(dir,name);
    call(join(source,setup),'install',root,'--component',component,'--key',key,'--package',source);
    return {root,data:join(root,'data'),path:call(join(root,setup),'path',root)};
  }
  const server=install('server','server');
  const trusted=install('trusted','agent');
  const agents={trusted};
  if(process.env.SMELTER_TEST_IMAGE) agents.isolated=install('isolated','agent');
  const programs={smelter:server.path,'smelter-agent':trusted.path,
    'smelter-game':call(join(trusted.root,setup),'path',trusted.root,'--game')};
  return {serverDir:server.data,programs,agents,installMs:Math.round(performance.now()-begin)};
}
