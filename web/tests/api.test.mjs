import assert from 'node:assert/strict';
import test from 'node:test';
import { active, client, commandText, parseCommand } from '../src/api.ts';
import {createHash} from 'node:crypto';

test('polls a bounded window including active jobs and requests history by cursor',async t=>{
  const calls=[];
  t.mock.method(globalThis,'fetch',async url=>{calls.push(url);return Response.json([])});
  const api=client('reader');
  await api.list();
  await api.list('older');
  assert.deepEqual(calls,['/api/v1/runs?limit=200&include_active=true','/api/v1/runs?limit=200&before=older']);
});

test('QA downloads bind the selected version, byte count and content hash',async t=>{
  const sha256=createHash('sha256').update('abc').digest('hex');
  const row={id:'old',size:3,sha256};
  let content='abc';
  t.mock.method(globalThis,'fetch',async (url,opts)=>{
    assert.equal(url,'/api/v1/channels/old/download');
    assert.equal(opts.headers.Authorization,'Bearer reader');
    assert.equal(opts.redirect,'error');
    return new Response(content,{headers:{'x-smelter-sha256':sha256,'content-length':'3'}});
  });
  const api=client('reader');
  assert.equal(await (await api.channelFile(row)).text(),'abc');
  await assert.rejects(api.channelFile({...row,sha256:'bad'}));
  content='def';
  await assert.rejects(api.channelFile(row),/checksum/);
  content='ab';
  await assert.rejects(api.channelFile(row),/Incomplete/);
});

test('channel history and confirmed rollback preserve the reviewed head and request ID',async t=>{
  const calls=[];
  t.mock.method(globalThis,'fetch',async (url,opts)=>{
    calls.push([url,opts.method,opts.body && JSON.parse(opts.body)]);
    return Response.json([]);
  });
  const api=client('publisher');
  const change={project:'tide',channel:'qa',action:'rollback',target_id:'old',expected_id:'current',request_id:'unique',confirm:true};
  await api.deliveries('demo/test');
  await api.change(change);
  assert.deepEqual(calls,[
    ['/api/v1/channels?project=demo%2Ftest','GET',undefined],
    ['/api/v1/channels','POST',change],
  ]);
});

test('game evidence uses authorized reads and checks the expected artifact digest', async t => {
  const file={path:'screen.png',sha256:'abc',size:3};
  t.mock.method(globalThis,'fetch',async (url, opts) => {
    assert.equal(opts.headers.Authorization,'Bearer reader');
    assert.equal(opts.redirect,'error');
    if (url==='/api/v1/runs/r/game') return Response.json({screenshot:file});
    assert.equal(url,'/api/v1/runs/r/artifact?path=screen.png');
    return new Response('png',{headers:{'x-smelter-sha256':'abc','content-length':'3'}});
  });
  const api=client('reader');
  assert.deepEqual((await api.game('r')).screenshot,file);
  assert.equal((await api.screenshot('r',file)).type,'image/png');
  await assert.rejects(api.screenshot('r',{...file,sha256:'different'}));
  await assert.rejects(api.screenshot('r',{...file,path:'crash.dmp'}));
});

test('model preview and explicit approval are distinct requests', async t => {
  const calls = [];
  t.mock.method(globalThis,'fetch',async (url, opts) => {
    calls.push([url, opts.method, opts.body && JSON.parse(opts.body)]);
    return Response.json({});
  });
  const api = client('temporary');
  await api.report('attempt');
  await api.ask('attempt','Check CMake',true);
  assert.deepEqual(calls, [
    ['/api/v1/runs/attempt/diagnostics','GET',undefined],
    ['/api/v1/runs/attempt/ask','POST',{question:'Check CMake',yaml:true}],
  ]);
  const preview = {before:'old',after:'new',expires:123,signature:'signed'};
  await api.apply('game', preview);
  assert.deepEqual(calls[2],['/api/v1/projects/game/apply','POST',{preview,confirm:true}]);
});

test('preserves argument boundaries without shell expansion', () => {
  const args = ['C:\\Program Files\\example.exe', '--hello', 'a "b"', '', '$SECRET'];
  assert.deepEqual(parseCommand(JSON.stringify(args)), args);
  assert.equal(commandText({command: ['hello', 'x y', '', 'a"b']}), 'hello "x y" "" "a\\"b"');
  for (const invalid of ['[]', '[""]', '{}', '["hello", 3]', 'hello']) {
    assert.throws(() => parseCommand(invalid));
  }
});

test('poll until terminal, including while cancellation is pending', () => {
  for (const status of ['running', 'queued', 'cancelling']) assert.equal(active(status), true);
  for (const status of ['succeeded', 'failed', 'cancelled', 'lost']) assert.equal(active(status), false);
});

test('passes bearer only in header and follows server byte offsets', async t => {
  const calls = [];
  t.mock.method(globalThis, 'fetch', async (url, opts) => {
    calls.push([url, opts]);
    return Response.json({ text: 'да', next: 4, eof: false });
  });
  const api = client('test-only');
  const log = await api.logs('abc', 0);
  await api.logs('abc', log.next);
  await api.start(['program', 'a b']);
  await api.cancel('abc');
  assert.deepEqual(calls.map(([url]) => url), ['/api/v1/runs/abc/log?offset=0', '/api/v1/runs/abc/log?offset=4',
    '/api/v1/runs', '/api/v1/runs/abc/cancel']);
  assert.deepEqual(JSON.parse(calls[2][1].body), { command: ['program', 'a b'] });
  assert.equal(calls[3][1].method, 'POST');
  for (const [, opts] of calls) {
    assert.equal(opts.headers.Authorization, 'Bearer test-only');
    assert.equal(opts.redirect, 'error');
  }
});
