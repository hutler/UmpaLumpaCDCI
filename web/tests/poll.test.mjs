import assert from 'node:assert/strict';
import test from 'node:test';
import {client, ConflictError, staleReview} from '../src/api.ts';
import {poll} from '../src/poll.ts';

const settle = () => new Promise(resolve => setImmediate(resolve));

test('six-second reads surface the first result, then an error and recovery without overlap', async t => {
  const timers = t.mock.timers;
  timers.enable({apis:['setTimeout']});
  const events = [];
  let requests = 0;
  let active = 0;
  let peak = 0;
  const monitor = poll(5000, async () => {
    const id = ++requests;
    peak = Math.max(peak, ++active);
    await new Promise(resolve => setTimeout(resolve, 6000));
    active--;
    if (id === 2) throw Error('offline');
    return id;
  }, result => events.push(result), error => events.push(error.message));
  t.after(monitor.stop);
  for (let i=1; i<=3; i++) {
    timers.tick(5000);
    await settle();
    assert.equal(requests, i);
    assert.equal(events.length, i-1);
    timers.tick(1000);
    await settle();
    assert.equal(events.length, i);
    timers.tick(5000);
  }
  assert.equal(peak, 1);
  assert.deepEqual(events, [1,'offline',3]);
  monitor.stop();
  timers.tick(60000);
  await settle();
  assert.equal(requests, 4);
  assert.equal(events.length, 3);
});

test('switching project aborts the old request and ignores its late response', async t => {
  const calls = [];
  const records = [];
  t.mock.method(globalThis, 'fetch', (url,{signal}) => new Promise(resolve => {
    calls.push({url, signal, resolve});
  }));
  const api = client('reader');
  const open = project => poll(5000, signal => api.deliveries(project,signal),
    rows => records.push(rows), error => records.push(error));
  const old = open('old');
  old.stop();
  const next = open('next');
  t.after(next.stop);
  assert.equal(calls[0].signal.aborted, true);
  assert.equal(calls[1].signal.aborted, false);
  assert.equal(calls[1].url, '/api/v1/channels?project=next');
  calls[1].resolve(Response.json([]));
  await settle();
  calls[0].resolve(Response.json([{id:'stale'}]));
  await settle();
  assert.deepEqual(records, [[]]);
});

test('a post-mutation refresh waits for a new read and suppresses the obsolete result', async t => {
  const reads = [];
  const results = [];
  const monitor = poll(5000, () => new Promise(resolve => reads.push(resolve)),
    result => results.push(result), error => results.push(error));
  t.after(monitor.stop);
  const refreshed = monitor.refresh();
  assert.equal(reads.length, 1);
  reads[0]('before');
  await settle();
  assert.deepEqual(results, []);
  assert.equal(reads.length, 2);
  reads[1]('after');
  await refreshed;
  assert.deepEqual(results, ['after']);
});

test('a changed channel or a 409 invalidates the reviewed expected_id', async t => {
  const change = {project:'game', channel:'qa', action:'clear', expected_id:'v1', request_id:'id', confirm:true};
  assert.equal(staleReview(change, {id:'v1'}, false), false);
  assert.equal(staleReview(change, {id:'v2'}, false), true);
  assert.equal(staleReview(change, undefined, false), true);
  assert.equal(staleReview({...change, expected_id:null}, undefined, false), false);
  t.mock.method(globalThis, 'fetch', async (_url,opts) => {
    assert.equal(JSON.parse(opts.body).expected_id, 'v1');
    return new Response('changed',{status:409});
  });
  await assert.rejects(client('publisher').change(change), ConflictError);
  assert.equal(staleReview(change, {id:'v1'}, true), true);
});
