// The only M10 destination is a disposable local QA sink. It never contacts
// Steam, runs a shell or obtains human credentials.
import {createHash,randomUUID} from 'node:crypto';
import {DatabaseSync} from 'node:sqlite';
import {isAbsolute,join} from 'node:path';
import {closeSync,fsyncSync,openSync,readFileSync,realpathSync,unlinkSync,writeFileSync} from 'node:fs';
import {isDeepStrictEqual as same} from 'node:util';
import {requireAccess as check} from './m10-authority.mjs';
import {reserve,report} from './m10-machine.mjs';
const hash=v=>createHash('sha256').update(v).digest('hex');
const digest=v=>hash(JSON.stringify(v));
const canonical=v=>JSON.stringify(v,Object.keys(v).sort());

export function openPublisher({file,site,call}) {
  check(isAbsolute(file));
  const db=new DatabaseSync(file);
  db.exec(`PRAGMA synchronous=FULL;
    CREATE TABLE IF NOT EXISTS targets(project TEXT PRIMARY KEY, target TEXT, path TEXT, recipient TEXT,
      revision TEXT, fingerprint TEXT);
    CREATE TABLE IF NOT EXISTS journal(request_id TEXT PRIMARY KEY, params TEXT, recipient TEXT, phase TEXT);
    CREATE UNIQUE INDEX IF NOT EXISTS busy ON journal(recipient) WHERE phase IN ('preparing','sending','uncertain');`);
  const target=project=>db.prepare('SELECT * FROM targets WHERE project=?').get(project);
  const local=(id,phase)=>db.prepare('UPDATE journal SET phase=? WHERE request_id=?').run(phase,id);
  function configure({project,target:id,directory,confirmed}) {
    check(confirmed===true && isAbsolute(directory) && /^[a-zA-Z0-9_-]+$/.test(id));
    const path=realpathSync.native(directory);
    const recipient=digest(['local-qa',process.platform==='win32'?path.toLowerCase():path]);
    const fingerprint=digest(['qa-sink',recipient]);
    const revision=digest([project,id,fingerprint,randomUUID()]);
    db.prepare('INSERT OR REPLACE INTO targets VALUES(?,?,?,?,?,?)').run(project,id,path,recipient,revision,fingerprint);
    return {target:id,fingerprint,revision};
  }
  async function deliver({registration,approval,proof,continuation,afterWrite}) {
    const {local_project:project,executor_id,project_id}=registration;
    const {params,request_id}=JSON.parse(Buffer.from(proof.payload,'base64url'));
    const t=target(project);
    check(t && approval.confirmed===true && approval.executor_id===executor_id &&
      approval.request_id===request_id && approval.installation===site.installation && approval.project_id===project_id &&
      approval.local_project===project && same(params,approval.params) && registration.kind==='publisher' &&
      params.channel==='qa' && Number.isSafeInteger(params.size) && params.size>=0 &&
      ['target','fingerprint','revision'].every(k=>params[k]===t[k]) &&
      /^[a-f0-9-]{36}$/.test(request_id));
    const current=()=>check(site.ready() && target(project)?.revision===t.revision && realpathSync.native(t.path)===t.path);
    current();
    const {fields,renew,grant_id,job_id}=await reserve({site,registration,proof,continuation,operation:'delivery.send',params});
    const {installation,decision_id}=fields;
    const binding={installation,project,project_id,request_id,executor_id,decision_id,grant_id,job_id,
      recipient:t.recipient,params};
    const base={installation,request_id,binding};
    const sink=join(t.path,request_id+'.qa');
    const stage=file+'.'+request_id+'.part';
    let sending=false,prepared=false,owned=false;
    db.prepare("INSERT INTO journal VALUES(?,?,?,'preparing')").run(request_id,canonical(params),t.recipient);
    try {
      await call({...base,op:'delivery-intent',deadline:await renew()});
      prepared=true;
      const sha=createHash('sha256');
      const fd=openSync(stage,'wx',0o600);
      owned=true;
      try {
        let offset=0;
        do {
          const deadline=await renew();
          current();
          const {hex,size}=await call({...fields,op:'package',channel:'qa',event:params.assignment_id,
            run:params.run_id,attempt:params.attempt_id,sha256:params.sha256,offset,deadline});
          const bytes=Buffer.from(hex,'hex');
          check(Date.now()<deadline && size===params.size && bytes.length<=8192 &&
            (bytes.length>0 || !size) && offset+bytes.length<=size);
          sha.update(bytes);
          writeFileSync(fd,bytes);
          offset+=bytes.length;
        } while(offset<params.size);
        fsyncSync(fd);
      } finally {closeSync(fd);}
      check(sha.digest('hex')===params.sha256);
      const deadline=await renew();
      current();
      await call({...base,op:'delivery-sending',deadline});
      local(request_id,'sending');
      const bytes=readFileSync(stage);
      check(bytes.length===params.size && hash(bytes)===params.sha256);
      current();
      check(Date.now()<deadline);
      sending=true;
      writeFileSync(sink,bytes,{flag:'wx',mode:0o600,flush:true});
      await afterWrite?.();
      await call({...base,op:'delivery-result',phase:'uploaded',external_id:request_id});
      local(request_id,'uploaded');
    } catch (error) {
      const phase=sending?'uncertain':'failed';
      local(request_id,phase);
      if(prepared) {
        await call({...base,op:'delivery-result',phase});
        if(!sending) await report({site,call,request_id,decision_id});
      }
      throw error;
    } finally {if(owned) unlinkSync(stage);}
    return report({site,call,request_id,decision_id});
  }
  async function resolve({request_id,confirmed,absent=false}) {
    check(confirmed===true && /^[a-f0-9-]{36}$/.test(request_id));
    const base={installation:site.installation,request_id};
    const {phase,binding}=await call({...base,op:'delivery-status'});
    const row=db.prepare('SELECT * FROM journal WHERE request_id=?').get(request_id);
    const {params,recipient,decision_id,project}=binding;
    const t=target(project);
    check(row?.params===canonical(params) && row.recipient===recipient && t?.recipient===recipient &&
      realpathSync.native(t.path)===t.path);
    const path=join(t.path,request_id+'.qa');
    if(absent) {
      let missing=false;
      try {readFileSync(path);} catch(error){missing=error.code==='ENOENT';}
      check(missing && ['preparing','sending','uncertain'].includes(phase));
      await call({...base,binding,op:'delivery-result',phase:'failed'});
      local(request_id,'failed');
    } else {
      const bytes=readFileSync(path);
      check(bytes.length===params.size && hash(bytes)===params.sha256);
      if(['uncertain','sending'].includes(phase))
        await call({...base,binding,op:'delivery-result',phase:'reconciled',external_id:request_id});
      else check(['uploaded','reconciled'].includes(phase));
      local(request_id,'verified');
    }
    await report({site,call,request_id,decision_id});
    return {request_id,verified:!absent};
  }
  return {configure,deliver,resolve,close:()=>db.close()};
}
