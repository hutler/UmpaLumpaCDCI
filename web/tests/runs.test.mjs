import assert from 'node:assert/strict';
import test from 'node:test';
import {createHash} from 'node:crypto';
import {client,LimitError} from '../src/api.ts';
import {blocks,follow,followLog,tail} from '../src/follow.ts';
import {verifyArtifact,isDump,maxBrowserBytes} from '../src/artifact.ts';

const settle=()=>new Promise(resolve=>setImmediate(resolve));
test('a stalled list does not delay a log, including a terminal status racing the EOF',async t=>{
  const timers=t.mock.timers;
  timers.enable({apis:['setTimeout']});
  const stop=new AbortController();
  let requests=0,terminal=false;
  const list=Promise.withResolvers();
  follow(stop.signal,()=>{requests++;return list.promise},()=>assert.fail('stale list'),assert.fail);
  const chunks=[],offsets=[];
  const one=Promise.withResolvers();
  followLog(stop.signal,()=>terminal,async offset=>{
    offsets.push(offset);
    if(!offset) return one.promise;
    if(offsets.length===2) throw Error('offline');
    return {text:'end',next:7,eof:true};
  },async text=>{chunks.push(text)},e=>chunks.push(e.message));
  timers.tick(5000);
  assert.deepEqual(offsets,[0]);
  terminal=true;
  one.resolve({text:'🚀',next:4,eof:true});
  await settle();
  timers.tick(150);
  await settle();
  timers.tick(2000);
  await settle();
  timers.tick(5000);
  await settle();
  assert.deepEqual(offsets,[0,4,4]);
  assert.deepEqual(chunks,['🚀','offline','end']);
  assert.equal(requests,1);
  stop.abort();
  list.resolve();
  await settle();
});

test('abort ignores a late attempt and visible tail preserves whole characters',async()=>{
  const stop=new AbortController();
  const read=Promise.withResolvers();
  followLog(stop.signal,()=>false,()=>read.promise,assert.fail,assert.fail);
  stop.abort();
  read.resolve({text:'old',next:3,eof:true});
  await settle();
  assert.equal(tail('🚀'+'я'.repeat(499999)),'я'.repeat(499999));
  const huge='line\n'+'🚀я'.repeat(180000)+'\nfinal';
  const split=blocks(huge);
  assert.ok(split.length>1 && split.every(chunk=>chunk.isWellFormed()));
  assert.equal(split.join(''),huge);
  assert.equal(blocks('small\n'.repeat(20000)).length,1);
});

test('invalid token, missing permission, snapshot budget, AI budget and outage differ',async t=>{
  let status;
  t.mock.method(globalThis,'fetch',async()=>new Response('service',{status}));
  const api=client('test');
  status=401;
  await assert.rejects(api.access(),/expired/);
  status=403;
  await assert.rejects(api.build('demo'),/role/);
  status=429;
  await assert.rejects(api.build('demo',true),LimitError);
  await assert.rejects(api.retry('id',true),LimitError);
  await assert.rejects(api.ask('id','why?',false),/service/);
  status=500;
  await assert.rejects(api.retry('id',false),/Server error/);
});

test('artifact path, role and verification bind exact bytes to the chosen run',async t=>{
  const api=client('reader');
  const sha256=createHash('sha256').update('abc').digest('hex');
  const file={run_id:'id',path:'sub dir/file#1',sha256,size:3};
  const headers={'content-length':'3','x-smelter-sha256':sha256};
  const {signal}=new AbortController();
  const progress=[];
  const verify=response=>verifyArtifact(file,response,signal,n=>progress.push(n));
  t.mock.method(globalThis,'fetch',async (url,options)=>{
    assert.equal(url,'/api/v1/runs/id/artifact?path=sub%20dir%2Ffile%231');
    assert.equal(options.headers.Authorization,'Bearer reader');
    return new Response('abc',{headers});
  });
  assert.equal(await (await verify(await api.artifact(file,signal))).text(),'abc');
  assert.deepEqual(progress,[0,3]);
  await assert.rejects(verify(new Response('ab',{headers})),/Incomplete/);
  await assert.rejects(verify(new Response('def',{headers})),/mismatch/);
  await assert.rejects(verify(new Response('abc',{headers:{...headers,'content-length':'4'}})),/metadata/);
  await assert.rejects(verify(new Response('abcd',{headers})),/size/);
  const interrupted=new ReadableStream({
    start(c){c.enqueue(new Uint8Array([97]))},
    pull(c){c.error(Error('connection interrupted'))},
  });
  await assert.rejects(verify(new Response(interrupted,{headers})),/interrupted/);
  await assert.rejects(verify(new Response(null,{status:404})),/removed/);
  await assert.rejects(verify(new Response(null,{status:500})),/verify/);
  assert.ok(isDump('core.DMP'));
  assert.ok(!isDump('screen.png'));
  const huge={...file,size:maxBrowserBytes+1};
  await assert.rejects(verifyArtifact(huge,new Response('abc',{headers}),signal,assert.fail),/metadata/);
  const controller=new AbortController();
  await assert.rejects(verifyArtifact(file,new Response('abc',{headers}),controller.signal,()=>controller.abort()),{name:'AbortError'});
});
