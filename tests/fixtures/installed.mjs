import {execFileSync} from 'node:child_process';
import {copyFileSync,mkdirSync,readFileSync} from 'node:fs';
import {join,resolve} from 'node:path';
import {createHash} from 'node:crypto';
import assert from 'node:assert/strict';

// CI signs disposable local builds. For packaged releases use independently
// supplied trust values and the actual manifest and signature from the archive.
export function installed({dir,dirBin,file,upgrade=false}) {
  const call=(exe,...args)=>execFileSync(exe,args,{encoding:'utf8',windowsHide:true,timeout:60000}).trim();
  const setup=file('smelter-setup');
  let source=dirBin;
  const signed=process.env.SMELTER_TEST_PUBLIC_KEY;
  let key=signed;
  function verifySetup(pkg,expected) {
    const hash=createHash('sha256').update(readFileSync(join(pkg,setup))).digest('hex');
    assert.equal(hash,expected?.toLowerCase());
  }
  if(signed){
    verifySetup(source,upgrade ? process.env.SMELTER_PREVIOUS_SETUP_SHA256 : process.env.SMELTER_TEST_SETUP_SHA256);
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
  const publisher=upgrade && install('publisher','publisher');
  const agents={trusted};
  if(process.env.SMELTER_TEST_IMAGE) agents.isolated=install('isolated','agent');
  const programs={smelter:server.path,'smelter-agent':trusted.path,
    'smelter-game':call(join(trusted.root,setup),'path',trusted.root,'--game')};
  let updaterDir;
  function switchVersion(candidate) {
    assert.ok(!agents.isolated && (!signed || upgrade), 'Use a separate upgrade test without an isolated agent');
    let args=['rollback'];
    if(candidate && signed) {
      verifySetup(candidate,process.env.SMELTER_TEST_SETUP_SHA256);
      updaterDir=candidate;
      args=['update','--package',candidate];
    } else if(candidate) {
      const pkg=join(dir,'candidate');
      mkdirSync(pkg);
      for (const name of ['smelter','smelter-agent','smelter-game','smelter-setup'])
        copyFileSync(join(candidate,file(name)),join(pkg,file(name)));
      call(process.execPath,resolve(import.meta.dirname,'../../scripts/sign-release.mjs'),
        'sign',join(dir,'temporary.key'),pkg);
      updaterDir=pkg;
      args=['update','--package',pkg];
    }
    for (const target of [server,trusted,publisher].filter(Boolean)) {
      // The bootstrap executable in ROOT is never replaced by update.
      const updater=join(updaterDir,setup);
      call(updater,args[0],target.root,...args.slice(1));
      target.path=call(updater,'path',target.root);
    }
    programs.smelter=server.path;
    if(publisher) assert.equal(call(publisher.path,'--version'),call(server.path,'--version'));
    programs['smelter-agent']=trusted.path;
    programs['smelter-game']=call(join(trusted.root,setup),'path',trusted.root,'--game');
  }
  return {serverDir:server.data,programs,agents,installMs:Math.round(performance.now()-begin),switchVersion};
}
