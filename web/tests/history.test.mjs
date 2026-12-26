import assert from 'node:assert/strict';
import test from 'node:test';
import {client} from '../src/api.ts';
import {attempts, fillGap, gapAnchor, mergeHistory, reconcile} from '../src/history.ts';

const page = (high,n=200) => Array.from({length:Math.min(high,n)},(_,i)=>({run_id:String(high-i),status:'succeeded'}));
for (const added of [0,1,200,201,250,450]) {
  test('page continuity with '+added+' new runs and a concurrent older page',async()=>{
    const previous=page(300), list=page(300+added);
    const {updates}=await reconcile(previous,[],list,assert.fail);
    // The operator requested page 2 before the poll, but it returns afterwards.
    let rows=mergeHistory(previous,[],list,updates,true);
    const anchor=gapAnchor(previous,list);
    let reads=0;
    if(anchor) {
      let cursor=Number(list[199].run_id);
      for (;;) {
        const batch=page(cursor-1);
        const result=fillGap(rows,anchor,batch);
        rows=result.rows;
        reads++;
        if(result.complete) break;
        assert.ok(reads<=2);
        cursor=Number(batch.at(-1).run_id);
      }
    }
    assert.equal(reads,Math.floor(added/200));
    rows.push(...page(100));
    assert.deepEqual([...list,...rows],page(300+added,300+added));
    assert.deepEqual((await reconcile(list,rows,list,assert.fail)).alerts,[]);
  });
}

test('active rows beyond the cursor do not hide a gap and a later poll preserves its position',()=>{
  const active={run_id:'300',status:'running'};
  const previous=[active,...page(299,199)],list=[...page(750),active];
  const anchor=gapAnchor(previous,list);
  assert.equal(anchor,'300');
  const first=fillGap(mergeHistory(previous,page(100),list,new Map()),anchor,page(550));
  assert.equal(first.complete,false);
  const next=[...page(760),active];
  const second=fillGap(mergeHistory(list,first.rows,next,new Map()),anchor,page(350));
  const merged=[...next.slice(0,200),...second.rows];
  assert.equal(second.complete,true);
  assert.deepEqual(merged.map(r=>r.run_id),page(760,760).map(r=>r.run_id));
  assert.equal(merged.find(r=>r.run_id==='300').status,'running');
});

const recent = Array.from({length:200}, (_, i) => ({run_id:'new-'+i, status:'succeeded'}));

test('a pipeline beyond the first page preserves its steps, retry and distinct logs', async t => {
  const runs = [
    {job_id:'compile', run_id:'retry', attempt_id:'a2', status:'succeeded'},
    {job_id:'test', run_id:'tests', attempt_id:'a3', status:'succeeded'},
    {job_id:'compile', run_id:'first', attempt_id:'a1', status:'lost'},
  ];
  const calls = [];
  t.mock.method(globalThis, 'fetch', async url => {
    calls.push(url);
    if (url === '/api/v1/pipelines/old') return Response.json({plan:{config_hash:'abc'}, runs});
    return Response.json({text:url.split('/')[4], eof:true});
  });
  const api = client('reader');
  const pipeline = await api.pipeline('old');
  assert.equal(pipeline.plan.config_hash, 'abc');
  const steps = attempts(pipeline.runs);
  assert.deepEqual(steps.map(({run,previous}) => [run.run_id, run.attempt_id, previous]),
    [['retry','a2',false], ['tests','a3',false], ['first','a1',true]]);
  for (const {run} of steps) assert.equal((await api.logs(run.run_id, 0)).text, run.run_id);
  assert.deepEqual(calls, ['/api/v1/pipelines/old', '/api/v1/runs/retry/log?offset=0',
    '/api/v1/runs/tests/log?offset=0', '/api/v1/runs/first/log?offset=0']);
});

for (const [status, final] of [['queued','cancelled'], ['running','succeeded']]) {
  test('an old '+status+' job leaves the active window with one '+final+' alert', async () => {
    const active = {run_id:'old', status};
    const previous = [...recent, active];
    const older = [{run_id:'201',status:'failed'}, active];
    const finished = {...active,status:final};
    const calls = [];
    const lookup = async id => { calls.push(id); return finished; };
    const {updates, alerts} = await reconcile(previous, older, recent, lookup);
    assert.deepEqual(alerts, [finished]);
    // A second page arrived while the final status was being fetched.
    const extra = {run_id:'older',status:'lost'};
    const history = mergeHistory(previous, [...older,extra], recent, updates);
    assert.deepEqual(history, [older[0], finished, extra]);
    assert.deepEqual((await reconcile(recent, history, recent, lookup)).alerts, []);
    // A stale history response alone must not trigger another notification.
    const late = await reconcile(recent, older, recent, lookup);
    assert.deepEqual(late.alerts, []);
    assert.deepEqual(late.updates.get('old'), finished);
    assert.deepEqual(calls, ['old','old']);
  });
}

test('new entries displace the oldest recent run into loaded history only once', async () => {
  const next = [{run_id:'new',status:'running'}, ...recent.slice(0,199)];
  const older = [{run_id:'old',status:'cancelled'}];
  const {updates, alerts} = await reconcile(recent, older, next, assert.fail);
  assert.deepEqual(alerts, []);
  const history = mergeHistory(recent, older, next, updates);
  assert.deepEqual(history, [recent[199], ...older]);
  assert.deepEqual(mergeHistory(next, history, next, updates), history);
});

test('the queue is an optional read that can fail independently of the live log', async t => {
  const queue = {
    agents:[{id:'runner', os:'windows', labels:['editor'], busy:true, isolation:false}],
    waiting:[{run_id:'old', wait_ms:8000, reasons:['busy']}],
  };
  let available = false;
  t.mock.method(globalThis, 'fetch', async (url, opts) => {
    assert.equal(opts.headers.Authorization, 'Bearer reader');
    if (url === '/api/v1/queue') return available ? Response.json(queue) : new Response('missing',{status:404});
    assert.equal(url,'/api/v1/runs/old/log?offset=0');
    return Response.json({text:'log', next:3, eof:true});
  });
  const api = client('reader');
  await Promise.all([assert.rejects(api.queue(), /missing/), api.logs('old',0).then(log=>assert.equal(log.text,'log'))]);
  available = true;
  assert.deepEqual(await api.queue(), queue);
});
