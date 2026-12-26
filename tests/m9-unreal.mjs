// Launched by m9-unreal.ps1 -BinDir. The project is created for this run only.
import assert from 'node:assert/strict';
import { execFile, execFileSync, spawnSync } from 'node:child_process';
import { createReadStream, existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { randomUUID } from 'node:crypto';
import { createServer } from 'node:http';
import { once } from 'node:events';
import { promisify } from 'node:util';
import { join } from 'node:path';
import { setup, until } from './harness.mjs';

async function checkFiles(dir,token) {
  const canaries = [Buffer.from(token), Buffer.from(token,'utf16le')];
  for (const entry of readdirSync(dir,{withFileTypes:true,recursive:true})) {
    if (!entry.isFile()) continue;
    assert.notEqual(entry.name.toLowerCase(),'makefile.ubt');
    let tail = Buffer.alloc(0);
    for await (const bytes of createReadStream(join(entry.parentPath,entry.name),{highWaterMark:1024*1024})) {
      const chunk = Buffer.concat([tail,bytes]);
      assert.ok(!canaries.some(needle=>chunk.includes(needle)),'Credential leaked to a build product '+entry.name);
      tail = chunk.subarray(-128);
    }
  }
}

// Exercise the installed UBT's static credential path against a synthetic
// loopback-only 401 response. The production adapter itself requires HTTPS.
if (process.argv[2] === '--auth') {
  const [engine,dir] = process.argv.slice(3);
  const token = randomUUID();
  let seen = 0, authorized = 0;
  const mock = createServer((req,res)=>{
    seen++;
    if (req.headers.authorization === 'Bearer '+token) authorized++;
    res.writeHead(401,{'content-type':'application/json'}).end('{}');
  }).listen(0,'127.0.0.1');
  await once(mock,'listening');
  const endpoint = 'http://127.0.0.1:'+mock.address().port;
  const env = Object.fromEntries(Object.entries(process.env)
    .filter(([name])=>!/^(UBT_|UBA_|UE_HORDE|HORDE_|UE_XMLCONFIG|UE_BUILD_|HTTP_PROXY|HTTPS_PROXY|ALL_PROXY)/i.test(name)));
  Object.assign(env,{TEMP:dir,TMP:dir,DOTNET_CLI_HOME:dir,DOTNET_CLI_TELEMETRY_OPTOUT:'1',
    IsBuildMachine:'1'});
  const xml = join(process.env.LOCALAPPDATA,'AutomationTool','Saved','Logs','config.bin');
  const field = text => {
    const bytes=Buffer.from(text);
    assert.ok(bytes.length<128);
    return Buffer.concat([Buffer.of(bytes.length),bytes]);
  };
  writeFileSync(xml,Buffer.concat([Buffer.from([2,0,0,0,0,0,0,0,1,0,0,0]),
    field('UnrealBuildAcceleratorHordeConfig'), Buffer.of(1,0,0,0),
    field('HordeToken'),field(token),field(xml)]),{flag:'wx'});
  try {
    const result = await promisify(execFile)(join(engine,'Binaries/ThirdParty/DotNet/10.0/win-x64/dotnet.exe'),
      [join(engine,'Binaries/DotNET/UnrealBuildTool/UnrealBuildTool.dll'),'Probe','Win64','Development',
       '-Project='+join(dir,'Probe.uproject'),'-XmlConfigCache='+xml,'-Log='+join(dir,'build.log'),
       '-UBARootDir='+join(dir,'uba'),'-NoXGE','-NoSNDBS','-NoFASTBuild','-nocache','-UBA','-NoUBTMakefiles',
       '-UBAHost=127.0.0.1','-UBAHorde='+endpoint,'-UBAHordeCluster=test','-UBAHordePool=mock','-UBAHordeMaxWorkers=1'],
      {cwd:dir,env,timeout:60000,windowsHide:true}).catch(e=>e);
    assert.ok(!result.killed && seen>0 && seen===authorized, 'UBT must use the static bearer on loopback only');
    const log = result.stdout+result.stderr+readFileSync(join(dir,'build.log'),'utf8');
    assert.ok(!log.includes(token) && !log.includes('Open the following URL'));
    assert.match(log,/Received HTTP 401 from /);
    await checkFiles(dir,token);
    console.log('Isolated UBT 401, authenticated requests:',seen,'exit:',result.code??0,'no credential in build products');
  } finally { mock.close(); }
} else {
const h = await setup();
const { cli, dir, agentDir, vcs: repo } = h;
try {
  const config = JSON.parse(readFileSync(join(repo,'engine.json'),'utf8'));
  const git = (...args) => execFileSync('git',['-C',repo,...args],{windowsHide:true,stdio:'pipe'});
  git('init','-b','main');
  git('add','Probe.uproject','Source');
  git('-c','user.name=Smelter','-c','user.email=test@example.org','-c','commit.gpgsign=false','commit','-m','probe');
  const file = join(dir,'probe.yml');
  const artifacts = ['Probe.exe','tbb12.dll','tbbmalloc.dll'].map(name=>'src/Binaries/Win64/'+name);
  const accelerator = {provider:'uba',profile:'build',mode:'required'};
  const command = ['ubt','Probe','Win64','Development','-Project=src/Probe.uproject'];
  writeFileSync(file, JSON.stringify({version:1,sources:[{kind:'git',url:repo,branch:'main',path:'src'}],
    jobs:{build:{command,accelerator,artifacts}}}));
  const project = cli('accelerator-project',file).project;
  mkdirSync(agentDir,{recursive:true});
  writeFileSync(join(agentDir,'accelerators.json'),JSON.stringify([
    {provider:'uba',profile:'build',projects:[project],config}
  ]));
  await h.startServer();
  h.startAgent();
  const id = cli('pipeline',file).runs[0].run_id;
  const status = await until(() => {
    const run = cli('status',id);
    return ['succeeded','failed','cancelled','lost'].includes(run.status) && run;
  },180000);
  const logs = cli('logs',id).text;
  console.log(config.engine_build,status.status,status.acceleration,logs);
  assert.equal(status.status,'succeeded');
  assert.equal(status.acceleration.incomplete,false);
  assert.equal(status.acceleration.remote,0);
  assert.ok(status.acceleration.local >= 4);
  assert.equal(status.acceleration.fallback,false);
  assert.ok(!logs.includes(repo) && !logs.includes(config.engine_root));
  const binary = join(dir,'Probe.exe');
  for (const artifact of artifacts) {
    cli('download',id,artifact,'--out',join(dir,artifact.split('/').at(-1)));
  }
  const check = spawnSync(binary,['-unattended','-nullrhi','-nosound'],{windowsHide:true,cwd:dir,timeout:30000});
  assert.ifError(check.error);
  assert.equal(check.status,42);
  assert.ok(!existsSync(join(process.env.LOCALAPPDATA,'AutomationTool','Saved','Logs')));
  console.log('Smelter Win64 C++ artifact returned 42');
} finally {
  await h.cleanup();
}
}
