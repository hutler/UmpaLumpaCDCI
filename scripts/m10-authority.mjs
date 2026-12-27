// Trusted process only. The mTLS extension is a different endpoint from M07.
import {request} from 'node:https';
import {randomUUID} from 'node:crypto';
import {isDeepStrictEqual as same} from 'node:util';

export function requireAccess(value) {
  if (!value) throw Object.assign(Error('Managed operation denied'), {code:'denied'});
}
const check = requireAccess;
export const extension = 'smelter.m10.v1';
export const matrix = {
  human:['runs.read','logs.read','build.start','build.cancel','build.retry','build.publish','channel.package'],
  agent:['runs.read'], service:['runs.read','build.start'], builder:['channel.package'],
  worker:['worker.claim','worker.submit'], publisher:['delivery.send'], installer:[]
};
export function extensionTransport({origin, installation, cert, key, ca}) {
  check(new URL(origin).origin === origin && origin.startsWith('https://') &&
    /^[A-Za-z0-9][A-Za-z0-9_-]{0,95}$/.test(installation) && cert && key && ca);
  return body => new Promise((resolve,reject) => {
    const req = request(origin+'/adapter/'+installation+'/'+extension, {
      method:'POST', cert, key, ca, rejectUnauthorized:true, minVersion:'TLSv1.3', agent:false,
      signal:AbortSignal.timeout(3500), headers:{'Content-Type':'application/json',Accept:'application/json'}
    }, async response => {
      try {
        check(response.statusCode===200 && /^application\/json(?:;|$)/i.test(response.headers['content-type']));
        let size=0;
        const parts=[];
        for await (const chunk of response) {
          size+=chunk.length;
          check(size<=32768);
          parts.push(chunk);
        }
        resolve(JSON.parse(Buffer.concat(parts).toString('utf8')));
      } catch (error) { reject(error); }
      finally { response.destroy(); }
    });
    req.once('error',reject);
    req.end(JSON.stringify(body));
  });
}
const echo=(expected,answer)=>Object.keys(expected).every(k=>same(answer?.[k],expected[k]));
export async function capabilities(post,{installation,generation,sequence}) {
  const question={action:'capabilities',installation,extension,generation,sequence};
  const answer=await post(question);
  check(echo(question,answer) && answer.ok!==false && answer.contract_version===1 &&
    answer.capability_version===1 && same(answer.operation_matrix,matrix));
  return extension;
}
export function localPolicy(accounts) {
  const people=new Map(), ids=new Set(), projects=new Map();
  for(const person of structuredClone(accounts)) {
    const {subject,local_id,memberships}=person;
    check(subject && local_id && !people.has(subject) && !ids.has(local_id) && memberships.length);
    ids.add(local_id);
    const seen=new Set();
    for(const {project_id,local_project,rights,channels} of memberships) {
      check(project_id && local_project && !seen.has(project_id) &&
        rights.every(r=>matrix.human.includes(r)) && channels.every(c=>['qa','release-candidate'].includes(c)));
      check(!projects.has(project_id) || projects.get(project_id)===local_project);
      projects.set(project_id,local_project);
      seen.add(project_id);
    }
    people.set(subject,person);
  }
  check(new Set(projects.values()).size===projects.size);
  const match=(row,member)=>member.project_id===row.project_id && member.local_project===row.local_project &&
    member.rights.includes(row.operation) && (row.operation==='channel.package' ?
      row.object_type==='channel' && member.channels.includes(row.object_id) :
      row.object_type==='project' && row.object_id===member.local_project);
  function accepts(row) {
    const person=people.get(row.principal_id);
    return person?.local_id===row.local_id && !!person?.memberships.some(m=>match(row,m));
  }
  return {people,users:[...ids],accepts,authorize:accepts};
}

// The issuer client owns nonce, state, PKCE, signature, audience, sid and expiry
// validation. There is deliberately no signIn(loginResult) entry point here.
export function createAuthority({installation,call,rp,client,bridge,post,policy,ready,sync}) {
  const sessions=new Map();
  function current(s) {
    const state=client.state();
    check(ready() && state.installation===installation && state.mode==='managed' &&
      !state.pendingAck && !state.reconcile && sessions.get(s.id)===s &&
      s.generation===state.generation && s.claims.exp*1000>Date.now());
  }
  function forget(s) {
    sessions.delete(s.id);
    if(s.origin) sessionsByOrigin.delete(s.origin);
    s.bound?.logout();
  }
  function expire() {
    for(const s of sessions.values()) {
      try { current(s); } catch { forget(s); }
    }
  }
  async function finish(attempt,callback) {
    const login=await rp.finish(attempt,callback);
    const {claims,accessToken}=login;
    const person=policy.people.get(claims.sub);
    check(person && claims.sid && (await rp.userinfo(accessToken)).sub===claims.sub);
    const state=client.state();
    const pins=new Set(state.assignments.filter(a=>a.principal_id===claims.sub && policy.accepts(a))
      .map(a=>JSON.stringify([a.request_id,a.version])));
    const s={id:randomUUID(),claims,accessToken,person,pins,generation:state.generation};
    sessions.set(s.id,s);
    function pinned(a) {
      return pins.has(JSON.stringify([a.request_id,a.version])) && a.principal_id===claims.sub && policy.accepts(a);
    }
    const scoped={
      state:()=>{current(s);const v=client.state();return {...v,assignments:v.assignments.filter(pinned)};},
      check:async input=>{current(s);const ok=await client.check(input);current(s);return ok;}
    };
    function assignment(member,operation,original) {
      return scoped.state().assignments.find(a=>a.project_id===member.project_id && a.operation===operation &&
        (!original || (a.request_id===original.assignment_id && a.version===original.assignment_version)));
    }
    async function verify(member,operation,original) {
      const row=assignment(member,operation,original);
      check(row && await scoped.check({local_id:person.local_id,principal_id:claims.sub,project_id:row.project_id,
        operation,object_type:row.object_type,object_id:row.object_id,access_token:accessToken}));
      check(assignment(member,operation,original));
    }
    async function projects() {
      const list=[];
      for(const m of person.memberships) {
        if(!scoped.state().assignments.some(a=>a.project_id===m.project_id && a.operation==='runs.read')) continue;
        await verify(m,'runs.read');
        list.push(m.project_id);
      }
      check(list.length);
      return list;
    }
    async function select(project) {
      current(s);
      s.bound?.logout();
      if(s.origin) sessionsByOrigin.delete(s.origin);
      s.bound=null;
      const member=person.memberships.find(m=>m.project_id===project);
      check(member);
      const id=randomUUID();
      s.origin=id;
      await verify(member,'runs.read');
      const local_id=person.local_id, local_project=member.local_project;
      await call({op:'m10-membership',installation,local_id,subject:claims.sub,project_id:project,project:local_project});
      const adapter=bridge({installation,accounts:new Map([[local_id,{...member,project:local_project}]]),
        call:async body=>{
          current(s);
          check(s.origin===id);
          const extra={};
          if(['start','retry'].includes(body.op)) {
            const row=assignment(member,'build.'+body.op);
            check(row);
            extra.origin={session:id,project_id:project,assignment_id:row.request_id,assignment_version:row.version};
          }
          const result=await call({...body,...extra,membership:project});
          current(s);
          check(s.origin===id);
          return result;
        }});
      const bound=await adapter.signIn({installation,client:scoped,rp,project,local_project,
        links:new Map([[claims.sub,{local_id}]])},login);
      current(s);
      check(s.origin===id);
      s.bound=bound;
      s.member=member;
      s.verify=verify;
      sessionsByOrigin.set(id,s);
      const actions=[...new Set(scoped.state().assignments.filter(a=>a.project_id===project &&
        (a.operation!=='channel.package' || a.object_id==='qa') &&
        Date.parse(a.expires_at)>Date.now()).map(a=>a.operation))];
      return {project,epoch:id,mode:'managed',role:actions.includes('build.start')?'operator':'reader',actions};
    }
    function run(epoch,op,args) {
      current(s);
      check(s.bound && epoch===s.origin);
      return s.bound.run(op,args);
    }
    try {
      const choices=await projects();
      return {choices,projects,select,run,active:()=>sessions.has(s.id),
        async logout(){
          forget(s);
          await rp.revoke(accessToken);
          // A pull already in flight can predate the issuer's logout event.
          // Drain it and finish a fresh acknowledged pull before re-entry.
          await sync();
          await sync();
        }};
    } catch (error) {forget(s);throw error;}
  }
  const sessionsByOrigin=new Map();
  async function origin(pipeline_id) {
    const start=Date.now();
    const o=await call({op:'m10-origin',installation,pipeline_id});
    check(ready() && o.installation===installation);
    let ttl=5000;
    if(o.session) {
      const s=sessionsByOrigin.get(o.session);
      check(s && s.origin===o.session && s.member.project_id===o.project_id &&
        s.member.local_project===o.local_project && o.actor==='psina:human:'+s.claims.sub);
      await s.verify(s.member,o.op==='retry'?'build.retry':'build.start',o);
      check(s.origin===o.session);
      ttl=Math.min(ttl,s.claims.exp*1000-start);
    } else {
      const {project_id,executor_id,grant_id,request_id,decision_id}=o;
      const question={action:'origin-check',installation,project_id,executor_id,grant_id,request_id,decision_id,receipt_id:pipeline_id};
      const answer=await post(question);
      check(echo(question,answer) && answer.allowed===true && answer.generation===o.generation &&
        Number.isSafeInteger(answer.ttl_ms) && answer.ttl_ms>0 && answer.ttl_ms<=5000);
      ttl=answer.ttl_ms;
    }
    const elapsed=Date.now()-start;
    check(ready() && elapsed>=0 && elapsed<ttl);
    return {allowed:true,ttl_ms:ttl-elapsed};
  }
  return {start:()=>{check(ready());return rp.start();},finish,expire,origin,
    clear(){for(const s of sessions.values()) forget(s);sessionsByOrigin.clear();},
    async backchannel(token) {
      const {sub,sid}=await rp.verifyLogout(token);
      for(const s of sessions.values()) if(s.claims.sid===sid && s.claims.sub===sub) forget(s);
    }};
}
