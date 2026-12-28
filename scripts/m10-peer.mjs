// One trusted bridge per product origin. The operator supplies a bound reader
// and registered object, not an arbitrary URL or browser-selected operation.
import {createServer} from 'node:https';
import {randomBytes} from 'node:crypto';
import {once} from 'node:events';

const random=()=>randomBytes(32).toString('base64url');
function check(value) {if(!value) throw Error('unavailable');}

export async function peerPortal({site,reader,issue,ref,routes,key,cert,listen}) {
  routes.peer(site);
  const shnir=site.kind==='shnir',name='__Host-'+site.kind;
  if(shnir) check(/^[0-9a-f]{32}$/.test(issue));
  const path=shnir?'/card/'+issue:routes.sourcePath(ref);
  const redirect=new URL(site.redirectUri),{origin}=redirect;
  const sessions=new Map(),pending=new Map();
  async function drop(id) {
    const s=sessions.get(id);
    if(!s) return;
    sessions.delete(id);
    await Promise.allSettled([s.read.close(),site.rp.revoke(s.accessToken)]);
  }
  function clean() {
    for(const [id,s] of pending) if(s.until<=Date.now()) pending.delete(id);
    for(const [id,s] of sessions) if(s.until<=Date.now()) void drop(id);
  }
  async function handle(req,res) {
    clean();
    const nonce=random();
    res.setHeader('Cache-Control','private, no-store');
    res.setHeader('Referrer-Policy','no-referrer');
    res.setHeader('X-Content-Type-Options','nosniff');
    res.setHeader('Content-Security-Policy',"default-src 'none'; script-src 'nonce-"+nonce+
      "'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'");
    check(req.headers.host===redirect.host && req.url.startsWith('/') &&
      !req.url.startsWith('//') && !req.headers.authorization);
    const url=new URL(req.url,origin);
    check(url.origin===origin && (!url.search || url.pathname==='/callback'));
    if(req.method==='POST' && url.pathname==='/backchannel') {
      check(req.headers['content-type']?.split(';')[0]==='application/x-www-form-urlencoded');
      let size=0;
      const chunks=[];
      for await(const part of req) {
        size+=part.length;
        check(size<=16384);
        chunks.push(part);
      }
      const params=new URLSearchParams(Buffer.concat(chunks).toString('utf8'));
      check(params.size===1);
      const {sid,sub}=await site.rp.verifyLogout(params.get('logout_token'));
      for(const [key,s] of sessions) if(s.sid===sid && s.sub===sub) await drop(key);
      res.writeHead(204);return res.end();
    }
    check(req.method==='GET');
    const id=req.headers.cookie?.split(/;\s*/).find(c=>c.startsWith(name+'='))?.slice(name.length+1);
    const go=(location,value)=>{
      res.writeHead(303,{'Set-Cookie':name+'='+value+'; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=300',Location:location});
      res.end();
    };
    if(url.pathname==='/callback') {
      const flow=pending.get(id);
      pending.delete(id);
      check(flow && flow.until>Date.now());
      const login=await site.rp.finish(flow.attempt,url.href);
      const {claims,accessToken}=login;
      check(claims.iss===site.issuer && claims.azp===site.clientId && claims.sid &&
        claims.sub===site.subject && (await site.rp.userinfo(accessToken)).sub===claims.sub);
      const token=random();
      const read=await reader(login);
      sessions.set(token,{read,accessToken,sid:claims.sid,sub:claims.sub,
        until:Math.min(claims.exp*1000,Date.now()+300000)});
      return go(path,token);
    }
    const s=sessions.get(id);
    if(url.pathname===path) {
      if(!s) {
        check(pending.size+sessions.size<256);
        const attempt=await site.rp.start(),token=random();
        pending.set(token,{attempt,until:Date.now()+120000});
        return go(attempt.url,token);
      }
      res.setHeader('Content-Type','text/html; charset=utf-8');
      return res.end('<!doctype html><html lang="ru"><meta charset="utf-8"><title>'+site.kind+
        '</title><main></main><script nonce="'+nonce+'">('+display.toString()+')()</script></html>');
    }
    check(url.pathname==='/preview' && s);
    try {
      routes.peer(site);
      const result=await s.read(ref);
      check(sessions.get(id)===s && s.until>Date.now());
      if(shnir) check(result.issue_id===issue);
      const view=shnir?{issue:result.issue_id,revision:result.revision,href:routes.buildURL(result.build)}:result;
      res.setHeader('Content-Type','application/json');
      res.end(JSON.stringify(view));
    } catch {await drop(id);throw Error('unavailable');}
  }
  const server=createServer({key,cert,minVersion:'TLSv1.3',requestTimeout:10000,headersTimeout:8000},(req,res)=>{
    handle(req,res).catch(()=>{res.writeHead(403);res.end('unavailable');});
  });
  server.listen(Number(redirect.port)||443,listen??redirect.hostname);
  await once(server,'listening');
  const timer=setInterval(clean,1000);
  return {url:origin+path,async close(){
    clearInterval(timer);
    const stopped=once(server,'close');
    server.close();server.closeAllConnections();
    await stopped;
    await Promise.all([...sessions.keys()].map(drop));
  }};
}

function display() {
  const box=document.querySelector('main');
  let alive=true;
  function clear(){alive=false;box.replaceChildren();box.hidden=true;}
  window.onpagehide=clear;
  window.onpageshow=e=>{if(e.persisted) location.reload();};
  async function refresh() {
    if(!alive) return;
    try {
      const response=await fetch('/preview',{cache:'no-store',signal:AbortSignal.timeout(6000)});
      if(!response.ok) throw Error();
      const view=await response.json();
      if(!alive) return;
      if(view.href) {
        const a=document.createElement('a');
        a.href=view.href;a.rel='noopener noreferrer';a.textContent='Открыть попытку в Smelter';
        box.replaceChildren('Shnir · '+view.issue+' · '+view.revision+' ',a);
      } else {
        const pre=document.createElement('pre');
        pre.textContent=new TextDecoder().decode(Uint8Array.fromBase64(view.prefix_base64));
        box.replaceChildren('Lode · '+view.depot+' · '+view.branch+' · '+view.path+' · r'+view.revision,pre);
      }
      setTimeout(refresh,2000);
    } catch {clear();}
  }
  refresh();
}
