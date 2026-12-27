import assert from 'node:assert/strict';
import test from 'node:test';
import {client,ForbiddenError} from '../src/api.ts';

const file={id:'delivery',run_id:'id',path:'screen.png',size:3};
const signal=new AbortController().signal;
for (const [name,read] of Object.entries({
  status:api=>api.status('id'),
  list:api=>api.list(),
  write:api=>api.start(['echo']),
  artifact:api=>api.artifact(file,signal),
  channel:api=>api.channelFile(file),
  screenshot:api=>api.screenshot('id',file),
})) {
  test(name+' distinguishes forbidden resources from expired sessions',async t=>{
    const lifetime=new AbortController();
    let status=403,calls=0;
    t.mock.method(globalThis,'fetch',async()=>{calls++;return new Response('',{status})});
    const api=client('test',{signal:lifetime.signal,expired:()=>lifetime.abort()});
    await assert.rejects(read(api),ForbiddenError);
    assert.equal(lifetime.signal.aborted,false);
    status=401;
    await assert.rejects(read(api),/expired/);
    assert.equal(lifetime.signal.aborted,true);
    await assert.rejects(read(api),{name:'AbortError'});
    assert.equal(calls,2);
  });
}

test('one expiry cancels all pending reads and writes, revokes URLs and ignores late responses',async t=>{
  const lifetime=new AbortController();
  const signals=[],revoked=[];
  const late=Promise.withResolvers();
  let expires=0;
  const api=client('test',{signal:lifetime.signal,expired:()=>{expires++;lifetime.abort()}});
  t.mock.method(globalThis,'fetch',(url,{signal})=>{
    signals.push(signal);
    return url.endsWith('/access') ? new Response('',{status:401}) : late.promise;
  });
  t.mock.method(URL,'createObjectURL',()=>'blob:download');
  t.mock.method(URL,'revokeObjectURL',url=>revoked.push(url));
  api.downloadUrl(new Blob());
  const pending=[api.status('id'),api.logs('id',0),api.channelFile(file),api.artifact(file,signal),api.cancel('id')];
  await assert.rejects(api.access(),/expired/);
  assert.equal(signals.length,6);
  assert.ok(signals.every(s=>s.aborted));
  assert.deepEqual(revoked,['blob:download']);
  assert.throws(()=>api.downloadUrl(new Blob()),{name:'AbortError'});
  late.resolve(new Response('',{status:401}));
  await Promise.all(pending.map(request=>assert.rejects(request,{name:'AbortError'})));
  assert.equal(expires,1);
});
