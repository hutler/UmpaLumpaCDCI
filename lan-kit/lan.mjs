import {createHash,X509Certificate,createPrivateKey} from 'node:crypto';
import {readFileSync as read,writeFileSync as write,existsSync,lstatSync,realpathSync,mkdirSync} from 'node:fs';
import {join,dirname,isAbsolute} from 'node:path';
import {lookup} from 'node:dns/promises';
import {networkInterfaces} from 'node:os';
import {isIPv4} from 'node:net';
import {execFileSync} from 'node:child_process';
import {get} from 'node:https';
import {fileURLToPath,pathToFileURL} from 'node:url';

const kit=dirname(fileURLToPath(import.meta.url)),pkg=join(kit,'package');
const issuer='https://psina.studio.test:8443',origin='https://psina.studio.test:8444';
const web='https://smelter.studio.test:8446',redirectUri=web+'/callback';
const [, ,action,root,ip,input,...rest]=process.argv;
const out=x=>console.log(JSON.stringify(x));
const text=p=>read(p,'utf8').trim();
const hash=p=>createHash('sha256').update(read(p)).digest('hex');
const check=(ok,name)=>{if(!ok) throw Error(name);};
const run=(exe,args)=>execFileSync(exe,args,{encoding:'utf8',timeout:45000,stdio:['ignore','pipe','pipe']}).trim();
function f(p,secret=false) {
  const stat=lstatSync(p);
  check(stat.isFile() && (!secret || (stat.uid===process.getuid() && !(stat.mode&0o077))),'FILE_PERMISSIONS');
  return p;
}
async function address(ip) {
  check(isIPv4(ip)&&/^(10\.|192\.168\.|172\.(1[6-9]|2[0-9]|3[01])\.)/.test(ip),'PRIVATE_IP');
  check(Object.values(networkInterfaces()).flat().some(a=>!a.internal&&a.address===ip),'IP_NOT_LOCAL');
  for(const name of ['smelter','psina']) {
    const addresses=await lookup(name+'.studio.test',{all:true});
    check(addresses.length && addresses.every(a=>a.address===ip),'DNS_'+name);
  }
}
async function configure(setup,config) {
  check(isAbsolute(input)&&realpathSync(input)===input&&!existsSync(config),'INPUT_OR_ALREADY_CONFIGURED');
  await address(ip);
  const from=(file,secret=false)=>f(join(input,file),secret);
  const {installation,clientId,accounts}=JSON.parse(text(from('site.json')));
  check(/^[A-Za-z0-9][A-Za-z0-9_-]{0,95}$/.test(installation??'') && typeof clientId==='string' && clientId.length>0,'REGISTRATION');
  const {localPolicy}=await import(pathToFileURL(join(pkg,'scripts/m10-authority.mjs')));
  check(accounts.length>0 && accounts.every(a=>a.memberships.every(m=>m.project_id==='tide' && m.local_project==='tide' &&
    m.rights.includes('runs.read'))),'TIDE_MEMBERSHIP');
  localPolicy(accounts);
  const files={ca:'server-ca.pem',key:'adapter-key.pem',cert:'adapter.pem',webKey:'web-key.pem',webCert:'web.pem',secret:'client.secret'};
  for(const [k,file] of Object.entries(files)) from(file,['secret','key','webKey'].includes(k));
  check(text(from(files.secret)).length>0,'SECRET');
  const serverCA=from(files.ca),clientCA=from('adapter-ca.pem');
  check(hash(serverCA)!==hash(clientCA),'DISTINCT_CA');
  const webCert=new X509Certificate(read(from(files.webCert))),adapter=new X509Certificate(read(from(files.cert)));
  check(webCert.checkHost('smelter.studio.test') && webCert.checkPrivateKey(createPrivateKey(read(from(files.webKey)))),'WEB_CERT');
  check(adapter.checkPrivateKey(createPrivateKey(read(from(files.key)))),'ADAPTER_CERT');
  run('/usr/bin/openssl',['verify','-purpose','sslserver','-CAfile',serverCA,from(files.webCert)]);
  run('/usr/bin/openssl',['verify','-purpose','sslclient','-CAfile',clientCA,from(files.cert)]);
  const privateDir=join(root,'private');
  mkdirSync(privateDir,{mode:0o700});
  const paths={};
  for(const [k,file] of Object.entries(files)) {
    const dest=join(privateDir,file);
    write(dest,read(from(file)),{flag:'wx',mode:0o600});
    paths[k]=dest;
  }
  const settings={version:1,root,setup,psina:join(kit,'sdk'),file:join(privateDir,'adapter.sqlite'),
    installation,clientId,accounts,issuer,origin,redirectUri,listen:ip,...paths,executors:[]};
  write(config,JSON.stringify(settings,null,2)+'\n',{mode:0o600,flag:'wx'});
  out({ok:true,installation,redirectUri,logout:web+'/backchannel',adapter_sha256:adapter.fingerprint256.replaceAll(':','').toLowerCase()});
}
async function main(){
  check(process.platform==='linux'&&process.arch==='x64'&&process.getuid()!==0,'HOST');
  if(action==='verify' && !root) return out({ok:true,smelter:text(join(kit,'SOURCE')),node:process.version,platform:'linux-x64'});
  check(isAbsolute(root)&&root!=='/'&&!rest.length && (action==='configure'||!ip),'USAGE');
  const setup=join(root,'smelter-setup'),data=join(root,'data'),config=join(root,'private/operator.json');
  if(action==='install'){
    check(!existsSync(root)&&realpathSync(dirname(root))===dirname(root)&&!root.startsWith(kit+'/'),'NEW_ROOT');
    run(join(pkg,'smelter-setup'),['install',root,'--component','server','--key',text(join(kit,'public.key')),'--package',pkg]);
  }
  check(realpathSync(root)===root && hash(f(setup))===hash(join(pkg,'smelter-setup')),'SETUP_PIN');
  const bin=run(setup,['path',root]);
  if(action==='install'){
    run(bin,['--data-dir',data,'init']);
    write(join(data,'projects.json'),JSON.stringify({projects:[{name:'tide',file:'game.yml'}]}),{flag:'wx',mode:0o600});
    write(join(data,'game.yml'),'version: 1\njobs:\n  build:\n    command: [node, --version]\n    timeout_secs: 30\n',{flag:'wx',mode:0o600});
    return out({ok:true,project:'tide',state:'initialized'});
  }
  if(action==='configure') return configure(setup,config);
  const c=JSON.parse(text(f(config,true)));
  check(c.root===root&&c.setup===setup&&c.psina===join(kit,'sdk')&&c.issuer===issuer&&c.origin===origin&&c.redirectUri===redirectUri,'PIN');
  if(action==='check' || action==='serve') await address(c.listen);
  if(action==='check'){
    const ca=read(c.ca);
    const metadata=await new Promise((resolve,reject)=>{
      const req=get(issuer+'/.well-known/openid-configuration',{ca,agent:false,signal:AbortSignal.timeout(6000)},res=>{
        let body='';res.on('data',b=>body+=b);res.on('error',reject);res.on('end',()=>resolve(body));
      });req.on('error',reject);
    });
    check(JSON.parse(metadata).issuer===issuer,'OIDC_ISSUER');
    const {createTransport}=await import('./sdk/examples/adapter/transport.mjs');
    await createTransport({origin,ca,installation:c.installation,cert:read(c.cert),key:read(c.key)})({action:'hello'});
    return out({ok:true,oidc:true,mtls:true,portal:web});
  }
  check(['link','inspect','inventory','status','serve','recover'].includes(action),'USAGE');
  const host=join(dirname(bin),'scripts/m10-host.mjs');
  process.argv=[process.execPath,host,config,action];
  await import(pathToFileURL(host));
}
main().catch(e=>{
  const code=/^[A-Z_]{2,40}$/.test(e.message)?e.message:typeof e.code==='string' && /^[A-Z_]+$/.test(e.code)?e.code:'FAILED';
  console.error(JSON.stringify({ok:false,action,code}));process.exitCode=1;
});
