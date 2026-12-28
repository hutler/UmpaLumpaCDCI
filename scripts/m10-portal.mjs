import {createServer} from 'node:https';
import {randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {bindSmelterReader} from './psina-link.mjs';
import {requireAccess as check} from './m10-authority.mjs';

const random=()=>randomBytes(32).toString('base64url');
const name='__Host-smelter';
const cookie=value=>name+'='+value+'; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age='+(value?300:0);
async function read(req) {
  const chunks=[];
  let size=0;
  for await(const part of req) {
    size+=part.length;
    check(size<=16384);
    chunks.push(part);
  }
  return Buffer.concat(chunks).toString('utf8');
}
const actions=new Set(['head','package','runs','log','diagnostics','report','retry','start','cancel','publish']);
export async function portal({site,redirectUri,cert,key,listen='127.0.0.1',accounts,routes}) {
  const redirect=new URL(redirectUri);
  const {origin}=redirect;
  check(redirect.protocol==='https:' && redirect.href===origin+'/callback');
  const pending=new Map(),sessions=new Map();
  const projects=new Map(accounts.flatMap(a=>a.memberships.map(m=>[m.project_id,m.local_project])));
  function clean() {
    site.authority.expire();
    for(const [id,p] of pending) if(p.until<=Date.now()) pending.delete(id);
    for(const [id,s] of sessions) if(!s.user.active()) sessions.delete(id);
  }
  async function route(req,res) {
    clean();
    const nonce=random();
    res.setHeader('Cache-Control','private, no-store');
    res.setHeader('Referrer-Policy','no-referrer');
    res.setHeader('X-Content-Type-Options','nosniff');
    res.setHeader('Content-Security-Policy',"default-src 'none'; script-src 'nonce-"+nonce+
      "'; style-src 'nonce-"+nonce+"'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'");
    check(req.headers.host===redirect.host && req.url.startsWith('/') && !req.url.startsWith('//'));
    const url=new URL(req.url,origin);
    check(url.origin===origin);
    const id=req.headers.cookie?.split(/;\s*/).find(c=>c.startsWith(name+'='))?.slice(name.length+1);
    const session=sessions.get(id);
    const json=data=>{res.setHeader('Content-Type','application/json');res.end(JSON.stringify(data));};
    const go=(location,value)=>{res.writeHead(303,{'Set-Cookie':cookie(value),Location:location});res.end();};
    if(req.method==='GET') {
      if(url.pathname==='/') {
        res.setHeader('Content-Type','text/html; charset=utf-8');
        return res.end(page(nonce));
      }
      if(url.pathname==='/login') {
        check(pending.size<256);
        if(session) {sessions.delete(id);await session.user.logout().catch(()=>{});}
        const attempt=await site.authority.start(), key=random();
        pending.set(key,{attempt,until:Date.now()+300000});
        return go(attempt.url,key);
      }
      if(url.pathname==='/callback') {
        const p=pending.get(id);
        pending.delete(id);
        check(p && p.until>Date.now());
        const user=await site.authority.finish(p.attempt,url.href);
        const key=random();
        sessions.set(key,{user,csrf:random()});
        return go('/',key);
      }
      if(url.pathname==='/session' && session) {
        const projects=await session.user.projects();
        return json({projects,csrf:session.csrf,installation:site.installation,epoch:session.current?.epoch});
      }
      throw Error();
    }
    check(req.method==='POST');
    if(url.pathname==='/backchannel') {
      check(req.headers['content-type']?.split(';')[0]==='application/x-www-form-urlencoded');
      const params=new URLSearchParams(await read(req));
      check(params.size===1);
      await site.authority.backchannel(params.get('logout_token'));
      clean();
      return json({ok:true});
    }
    check(session && req.headers.origin===origin && req.headers['x-smelter-csrf']===session.csrf &&
      req.headers['content-type']==='application/json');
    const {user}=session;
    if(url.pathname==='/logout') {
      sessions.delete(id);
      res.setHeader('Set-Cookie',cookie(''));
      await user.logout();
      return json({ok:true});
    }
    const input=JSON.parse(await read(req));
    if(url.pathname==='/select') {
      const current=await user.select(input.project);
      session.current=current;
      return json({...current,local_project:projects.get(current.project)});
    }
    const {epoch,op,args}=input;
    check(url.pathname==='/action' && epoch && epoch===session.current?.epoch);
    if(op==='card') {
      const projectId=session.current.project;
      const reader=bindSmelterReader({installationId:site.installation,projectId,localProject:projects.get(projectId),
        session:{run:(op,args)=>user.run(epoch,op,args)}});
      const card=await reader.card(args);
      check(epoch===session.current?.epoch && user.active());
      return json({...card,source:routes?.sourceURL(args)});
    }
    check(actions.has(op));
    const data=await user.run(epoch,op,args);
    check(epoch===session.current.epoch && user.active());
    return json(data);
  }
  const server=createServer({key,cert,minVersion:'TLSv1.3',requestTimeout:10000,headersTimeout:8000},(req,res)=>{
    route(req,res).catch(()=>{
      if(!res.headersSent) res.writeHead(403,{'Content-Type':'application/json','Cache-Control':'no-store'});
      res.end('{"error":"unavailable"}');
    });
  });
  server.listen(Number(redirect.port)||443,listen);
  await once(server,'listening');
  const timer=setInterval(clean,1000);
  return {async close(){
    clearInterval(timer);
    site.authority.clear();
    server.close();
    server.closeAllConnections();
    await once(server,'close');
  }};
}

// No remote scripts, innerHTML or bearer credentials in browser storage.
function page(nonce) {
  return `<!doctype html><html lang="ru"><meta charset="utf-8"><meta name="viewport" content="width=device-width">
<title>Smelter · PSina</title><style nonce="${nonce}">
body{background:#121621;color:#f7f3e7;font:16px system-ui;max-width:70rem;margin:5vh auto;padding:1rem}
h1{color:#ffbd61}button,select,a{font:inherit;padding:.6rem;margin:.25rem;color:#79e0ce;background:#232c3d;border:1px solid #495769;border-radius:.3rem}
button,a{cursor:pointer}pre{white-space:pre-wrap;overflow-wrap:anywhere}button:hover{border-color:#ffbd61}
</style><h1>Smelter · PSina</h1><a href="/login">Войти через PSina</a>
<main hidden><p id="role"></p><select aria-label="Проект"></select><button id="refresh">Сборки</button><button id="qa" hidden>Канал QA</button>
<button id="start" hidden>Запустить</button><button id="logout">Выйти</button><section></section><aside></aside><pre></pre></main>
<script nonce="${nonce}">(${browser.toString()})()</script></html>`;
}

async function browser() {
  const $=q=>document.querySelector(q);
  const output=$('pre'),rows=$('section'),project=$('select');
  let session,epoch,revision=0,preview,localProject,actions=[];
  const fragment=location.hash.slice(1);
  if(fragment) history.replaceState(null,'','/');
  if(fragment.startsWith('build=') && fragment.length<2048)
    sessionStorage.setItem('smelter-ref',fragment.slice(6));
  function clear(){revision++;preview=null;output.textContent='';rows.replaceChildren();$('aside').replaceChildren();}
  function reset(){
    clear();epoch=null;session=null;project.replaceChildren();$('main').hidden=true;$('a').hidden=false;
    $('#role').textContent='';$('#start').hidden=$('#qa').hidden=true;
  }
  window.onpagehide=()=>{if(session) sessionStorage.removeItem('smelter-ref');reset();};
  window.onpageshow=e=>{if(e.persisted) location.reload();};
  async function fetchJSON(path,data) {
    const response=await fetch(path,{cache:'no-store',signal:AbortSignal.timeout(6000),
      ...(data?{method:'POST',headers:{'Content-Type':'application/json','X-Smelter-CSRF':session.csrf},
        body:JSON.stringify(data)}:{})});
    if(!response.ok) throw Error();
    return response.json();
  }
  async function action(op,args) {
    const at=revision;
    const value=await fetchJSON('/action',{epoch,op,args});
    if(revision!==at) throw Error();
    return value;
  }
  function button(label,fn,keep=false) {
    const b=document.createElement('button');
    b.textContent=label;b.onclick=async()=>{
      const active=++revision;
      $('aside').replaceChildren();
      if(!keep) preview=null;
      output.textContent='';b.disabled=true;
      try{await fn();}catch{if(active===revision) reset();}finally{b.disabled=false;}
    };
    rows.append(b);
  }
  const show=data=>{output.textContent=JSON.stringify(data,null,2);};
  async function list(offset=0) {
    clear();
    const {items,total}=await action('runs',{offset,limit:30});
    for(const {run,attempt,pipeline,status} of items) {
      const title=document.createElement('p');
      title.textContent=status+' · '+run;
      rows.append(title);
      if(attempt) {
        const ref={schema_version:1,installation_id:session.installation,project_id:project.value,
          local_project:localProject,pipeline_id:pipeline,run_id:run,attempt_id:attempt};
        button('Попытка',()=>card(ref));
        const link=document.createElement('a');
        link.textContent='Ссылка';
        link.href='/#build='+encodeURIComponent(JSON.stringify(ref));
        link.target='_blank';link.rel='noopener noreferrer';
        rows.append(link);
        button('Отчёт',async()=>show(await action('report',{run,attempt})));
        if(actions.includes('logs.read')) button('Журнал',async()=>{
          preview={op:'log',args:{run,attempt,offset:0}};
          output.textContent='';
          const decoder=new TextDecoder();
          let offset=0;
          while(true) {
            const {hex,size}=await action('log',{run,attempt,offset});
            if(!hex) break;
            const bytes=Uint8Array.fromHex(hex);
            output.textContent+=decoder.decode(bytes,{stream:true});
            offset+=bytes.length;
            if(offset===size) break;
          }
        });
      }
    }
    if(offset) button('Назад',()=>list(offset-30));
    if(offset+items.length<total) button('Дальше',()=>list(offset+30));
  }
  async function card(ref) {
    const {source,...result}=await action('card',ref);
    const times=await action('diagnostics',{run:ref.run_id,attempt:ref.attempt_id});
    preview={op:'card',args:ref};
    if(source) {
      const a=document.createElement('a');
      a.textContent='Открыть ревизию в Lode';a.rel='noopener noreferrer';a.href=source;
      $('aside').replaceChildren(a);
    }
    show({...ref,...result,...times});
  }
  async function download(head) {
    const {event,run,attempt,sha256,size}=head;
    const recipient=await window.showSaveFilePicker({suggestedName:head.path.split('/').pop()});
    const stream=await recipient.createWritable();
    try {
      let offset=0;
      do {
        const part=await action('package',{channel:'qa',event,run,attempt,sha256,offset});
        const bytes=Uint8Array.fromHex(part.hex);
        if(part.size!==size || (!bytes.length && size) || offset+bytes.length>size) throw Error();
        await stream.write(bytes);
        offset+=bytes.length;
      } while(offset<size);
      if((await action('head',{channel:'qa'})).event!==event) throw Error();
      await stream.close();
      show({size,sha256});
    } catch (error) {await stream.abort();throw error;}
  }
  async function select() {
    clear();epoch=null;
    $('#start').hidden=$('#qa').hidden=true;$('#role').textContent='';
    const selected=await fetchJSON('/select',{project:project.value});
    if(selected.project!==project.value) throw Error();
    epoch=selected.epoch;
    actions=selected.actions;
    $('#role').textContent=selected.mode+' · '+(selected.role==='operator'?'Оператор':'Читатель');
    $('#start').hidden=!actions.includes('build.start');
    $('#qa').hidden=!actions.includes('channel.package');
    localProject=selected.local_project;
    await list();
  }
  try {
    session=await fetchJSON('/session');
    for(const id of session.projects) project.add(new Option(id,id));
    const saved=sessionStorage.getItem('smelter-ref');
    sessionStorage.removeItem('smelter-ref');
    const ref=saved?JSON.parse(decodeURIComponent(saved)):null;
    if(ref) {
      if(!session.projects.includes(ref.project_id) || ref.installation_id!==session.installation) throw Error();
      project.value=ref.project_id;
    }
    $('main').hidden=false;$('a').hidden=true;
    project.onchange=()=>select().catch(reset);
    $('#refresh').onclick=()=>list().catch(reset);
    $('#qa').onclick=async()=>{
      clear();
      const active=revision;
      try{
        const head=await action('head',{channel:'qa'});
        preview={op:'head',args:{channel:'qa'},event:head.event};
        show(head);
        if(window.showSaveFilePicker) button('Скачать проверенный пакет',()=>download(head),true);
      }catch{if(active===revision) reset();}
    };
    $('#start').onclick=async e=>{
      clear();
      e.target.disabled=true;
      try{show(await action('start',{request_id:crypto.randomUUID()}));}
      catch{reset();}finally{e.target.disabled=false;}
    };
    $('#logout').onclick=async()=>{try{await fetchJSON('/logout',{});}finally{reset();}};
    await select();
    if(ref) await card(ref);
    setInterval(async()=>{
      if(!session) return;
      const active=revision;
      try {
        const info=await fetchJSON('/session');
        if(active!==revision) return;
        if(info.epoch!==epoch || !info.projects.includes(project.value)) return reset();
        if(preview) {
          const value=await action(preview.op,preview.args);
          if(preview.event && value.event!==preview.event) clear();
        }
      } catch {if(active===revision) reset();}
    },2000);
  } catch {reset();}
}
