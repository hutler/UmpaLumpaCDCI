// Deterministic F14 session double. No network, authority, real artifacts or identities.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {bindSmelterReader} from '../scripts/psina-link.mjs';

const fixture = file => JSON.parse(readFileSync(new URL('../docs/integrations/'+file+'.json',import.meta.url)));
const card=fixture('build-card');
const link=fixture('channel-package');
const site={installationId:'ci-a',projectId:'tide',localProject:'Tide'};
const row={run:card.run_id,pipeline:card.pipeline_id,attempt:card.attempt_id,status:'succeeded'};
const hash=b => createHash('sha256').update(b).digest('hex');
const discard = () => {};

function scenario(bytes=Buffer.from('abc')) {
  const request=structuredClone(link);
  request.artifact.sha256=hash(bytes);
  request.artifact.size=bytes.length;
  const calls=[];
  const state={
    row:{...row},
    denied:null,
    head:{event:link.channel.assignment_id,run:row.run,attempt:row.attempt,...request.artifact},
    bytes
  };
  const session={
    async run(op,args) {
      calls.push([op,args]);
      if (state.denied===op) throw Error('private upstream detail');
      if (op==='runs') {
        assert.equal(args.limit,100);
        if (!args.offset) return {total:101,items:Array(100).fill({...row,run:'different'})};
        assert.equal(args.offset,100);
        return {total:101,items:[{...state.row}]};
      }
      if (op==='head') {
        assert.deepEqual(args,{channel:'qa'});
        return {...state.head};
      }
      assert.equal(op,'package');
      const {offset}=args;
      const {event,run,attempt,sha256,size}=state.head;
      assert.deepEqual(args,{channel:'qa',offset,event,run,attempt,sha256});
      return {size,hex:state.bytes.subarray(offset,offset+8192).toString('hex')};
    }
  };
  return {reader:bindSmelterReader({...site,session}),request,session,calls,state};
}

{
  const {reader,state,calls}=scenario();
  assert.deepEqual(await reader.card(card),{status:'succeeded'});
  assert.deepEqual(await reader.card(fixture('source-shelf')),{status:'succeeded'});
  assert.deepEqual(calls.map(c=>c[0]),['runs','runs','runs','runs']);
  await assert.rejects(reader.download(card,discard),{code:'unsupported_operation'});
  for (const other of [fixture('unmapped-card'),{...card,installation_id:'ci-b'},
    {...card,local_project:'tide'},{...card,project_id:'other'}]) {
    await assert.rejects(reader.card(other),{code:'unavailable'});
  }
  for (const bad of [fixture('invalid-head'),{...card,token:'never'},{...link,artifact:null},
    {...link,channel:null},{...card,attempt_id:null},
    {...link,artifact:{...link.artifact,path:'../out'}},{...link,artifact:{...link.artifact,size:2**53}}]) {
    await assert.rejects(reader.card(bad),{code:'invalid_link'});
  }
  assert.equal(calls.length,4);
  for (const changed of ['pipeline','attempt','run']) {
    state.row={...row,[changed]:card.run_id===row[changed]?card.attempt_id:card.run_id};
    await assert.rejects(reader.card(card),{code:'unavailable'});
  }
}

for (const size of [0,3,8192,8193,21913]) {
  const bytes=Buffer.alloc(size,0x52);
  const {reader,request,calls,session}=scenario(bytes);
  const original=structuredClone(request);
  const out=[];
  const pending=reader.download(request,async b=>out.push(b));
  request.artifact.path='changed'; request.channel.name='release-candidate'; request.run_id='bad';
  session.run=()=>{throw Error('replaced session.run')};
  assert.deepEqual(await pending,{size,sha256:original.artifact.sha256});
  assert.deepEqual(Buffer.concat(out),bytes);
  assert.equal(calls.filter(([op])=>op==='package').length,Math.max(1,Math.ceil(size/8192)));
  assert.equal(calls.at(-1)[0],'head');
}

for (const key of ['event','attempt','run','sha256','size','path']) {
  const {reader,state,calls}=scenario();
  state.head[key]=key==='size'?4:'new';
  await assert.rejects(reader.download(link,discard),{code:'stale_reference'});
  assert(!calls.some(([op])=>op==='package'));
}
{
  const {reader,state}=scenario();
  delete state.head.path;
  await assert.rejects(reader.download(link,discard),{code:'unsupported_operation'});
}
for (const denied of ['runs','head','package']) {
  const {reader,state}=scenario();
  state.denied=denied;
  await assert.rejects(reader.download(link,discard),{code:'unavailable',message:'unavailable'});
}
{
  const {reader,state,request}=scenario(Buffer.alloc(9000));
  let written=0;
  await assert.rejects(reader.download(request,b=>{
    written+=b.length;
    state.denied='package';
  }),{code:'unavailable'});
  assert.equal(written,8192);
}
{
  const {reader,state}=scenario();
  await assert.rejects(reader.download(link,()=>{state.head.event='reassigned'}),{code:'stale_reference'});
  state.denied='runs';
  await assert.rejects(reader.card(card),{code:'unavailable'});
}
for (const denied of ['runs','head']) {
  const {reader,state}=scenario();
  await assert.rejects(reader.download(link,()=>{state.denied=denied}),{code:'unavailable'});
}
for (const altered of ['aba','missing','']) {
  const {reader,state}=scenario();
  state.bytes=Buffer.from(altered);
  await assert.rejects(reader.download(link,discard),{code:'integrity_error'});
}
console.log('PSina link checks passed: installation, paging, pinned attempt, channel, chunks, revocation and SHA-256');
