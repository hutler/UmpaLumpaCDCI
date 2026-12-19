import test from 'node:test';
import assert from 'node:assert/strict';
import {command,describe,eligible} from '../src/deploy.ts';

test('loss of publisher heartbeat never permits automatic retry',()=>{
  const state={target:{rollback:true},status:'pending',last_seen:1000,phase:'preparing'};
  assert.match(describe(state,2000),/Preparing/);
  state.phase='sending';
  assert.match(describe(state,2000),/Transferring/);
  assert.match(describe(state,47000),/Signal missing/);
  assert.equal(eligible(state),false);
  state.phase='uncertain';
  assert.match(describe(state,2000),/Reconciliation/);
  assert.equal(eligible(state),false);
});

test('retry and clean installation instructions refer to the selected target and operation',()=>{
  for(const status of ['idle','expired','failed']){
    const state={target:{rollback:false},status};
    assert.equal(eligible(state,'assign'),true);
    assert.equal(eligible(state,'rollback'),false);
  }
  for(const status of ['uploaded','restored','reconciled']){
    assert.equal(eligible({status}),false);
    assert.match(command('tide','store','qa-id','op-id',status),/verify tide store qa-id .* --operation op-id$/);
  }
  assert.match(command('tide','store','qa-id','op-id','pending'),/history tide --operation op-id/);
});
