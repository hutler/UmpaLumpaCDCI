// Private operator console. One process owns the data directory. JSON on
// inherited stdin is never read from a network socket or dispatched to Rust.
import {readFileSync,writeFileSync} from 'node:fs';
import {execFileSync} from 'node:child_process';
import {dirname,isAbsolute,join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {openSmelterHost} from './psina-host.mjs';
import {connectSite} from './m10-site.mjs';
import {portal} from './m10-portal.mjs';
import {navigation} from './m10-navigation.mjs';
import {requireAccess as check} from './m10-authority.mjs';
import {machine,reconcile} from './m10-machine.mjs';
import {openPublisher} from './m10-publisher.mjs';
import {createWorkerController} from './m10-worker.mjs';

const emit=result=>console.log(JSON.stringify(result));
const error=()=>emit({ok:false,code:'unavailable'});
async function main() {
  const [, ,file,command='serve']=process.argv;
  check(isAbsolute(file) && ['serve','status','link','inspect','inventory','recover'].includes(command));
  const config=JSON.parse(readFileSync(file,'utf8'));
  const {installation,root,setup,redirectUri,accounts}=config;
  check(config.version===1 && [root,setup,config.ca,config.key,config.cert,config.secret].every(isAbsolute));
  const binary=execFileSync(setup,['path',root],{encoding:'utf8',timeout:30000,windowsHide:true,
    stdio:['ignore','pipe','pipe']}).trim();
  check(resolve(dirname(binary),'scripts')===import.meta.dirname);
  const data=join(root,'data');
  const host=await openSmelterHost(binary,data);
  let site,http,workers,publisher,timer;
  const {call}=host;
  try {
    site=await connectSite(config,host);
    if(command!=='serve') {
      const result=command==='status'?await site.sync():command==='inspect'?await site.inspect():
        await site[command](JSON.parse(readFileSync(0,'utf8')));
      return emit({ok:true,result});
    }
    const status=await site.sync();
    check(status.ready);
    http=await portal({site,redirectUri,accounts,listen:config.listen,
      routes:config.navigation && navigation(config.navigation,config),
      key:readFileSync(config.webKey),cert:readFileSync(config.webCert)});
    timer=setInterval(()=>site.sync().catch(error),1500);
    emit({ok:true,status});
    const invoke=async input=>{
      const {op}=input;
      if(op==='status') return site.sync();
      if(op==='inventory') return site.inventory(input);
      if(op==='inspect') return site.inspect();
      check(site.ready());
      if(op==='reconcile') return reconcile({...input,site,call});
      if(op==='resolve') {
        publisher??=openPublisher({site,call,file:config.publisherFile});
        return publisher.resolve(input);
      }
      if(op==='configure') {
        publisher??=openPublisher({site,call,file:config.publisherFile});
        return publisher.configure(input);
      }
      const registration=config.executors?.find(e=>e.executor_id===input.executor_id);
      check(registration);
      if(op==='prove-key') {
        const {proof}=input;
        const p=JSON.parse(Buffer.from(proof.payload,'base64url'));
        check(p.action==='prove-key' && p.installation===installation && p.challenge &&
          ['executor_id','version','public_key'].every(k=>p[k]===registration[k]));
        check((await site.send({action:'machine',proof})).ok===true);
        return {proved:true};
      }
      if(op==='enroll' && registration.kind==='worker') {
        const {project_id:projectId,local_project:localProject,tokenFile}=registration;
        check(isAbsolute(tokenFile) && (!workers || workers.projectId===projectId));
        if(!workers) {
          const controller=await createWorkerController({call,installation,projectId,localProject,
            ready:site.ready,send:site.send,origin:site.authority.origin,listen:config.workerListen});
          workers={...controller,projectId};
        }
        const token=await workers.enroll({...registration,claim:input.claim,submit:input.submit});
        try {writeFileSync(tokenFile,JSON.stringify(token),{flag:'wx',mode:0o600});}
        catch(e){await workers.revoke(registration.executor_id);throw e;}
        return {address:workers.address,agent_id:token.agent_id};
      }
      if(op==='revoke-worker') {await workers.revoke(input.executor_id);return {revoked:true};}
      const {proof,continuation,approval}=input;
      if(op==='machine') return machine({site,call,registration,proof,continuation});
      if(op==='deliver') {
        publisher??=openPublisher({site,call,file:config.publisherFile});
        return publisher.deliver({registration,approval,proof,continuation});
      }
      throw Error();
    };
    const lines=createInterface({input:process.stdin,crlfDelay:Infinity});
    const stop=()=>lines.close();
    process.once('SIGINT',stop);
    process.once('SIGTERM',stop);
    // Keep serving after the operator closes stdin. Stop explicitly with stop.
    let stopped=false;
    for await(const line of lines) {
      try {
        check(Buffer.byteLength(line)<65536);
        const input=JSON.parse(line);
        if(input.op==='stop') {stopped=true;break;}
        emit({ok:true,result:await invoke(input)});
      } catch {error();}
    }
    if(!stopped && process.stdin.readableEnded)
      await new Promise(done=>{process.once('SIGINT',done);process.once('SIGTERM',done);});
  } finally {
    clearInterval(timer);
    try {await workers?.close();} finally {
      publisher?.close();
      await http?.close();
      await site?.close();
      await host.close();
    }
  }
}
main().catch(()=>{error();process.exitCode=1;});
