// Static examples for the proposed contract. No subprocess, network or Smelter data.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {isDeepStrictEqual as same} from 'node:util';
import {createRequire} from 'node:module';

const Ajv = createRequire(new URL('../../../sdk/package.json', import.meta.url))('ajv/dist/2020');
const load = name => JSON.parse(readFileSync(new URL(name + '.json', import.meta.url), 'utf8'));
const valid = new Ajv({strict: true}).compile(load('contract.schema'));
const examples = ['delivery', 'source', 'step', 'report'].map(load);
const [delivery, source, step, report] = examples;

// Check invariants that require more than the shape of one JSON object.
// The publisher still has to verify real bytes, permissions and durable state.
function inspect({manifest, valid: frames}) {
  if (!valid(manifest) || manifest.manifest_version !== 1) return 'invalid_manifest';
  if (!frames.every(f => valid(f) && f.type)) return 'invalid_frame';
  const [hello, ready, call] = frames;
  if (hello?.type !== 'hello') return 'order';
  if (frames.some(f => f.request !== hello.request)) return 'wrong_request';
  if (ready?.type === 'error' && frames.length === 2) return 'error';
  if (ready?.type !== 'ready' || call?.type !== 'execute') return 'order';
  if (!same(ready.identity, manifest.identity)) return 'wrong_identity';
  if (![hello, manifest].every(m => m.wire.includes(ready.wire))) return 'incompatible';
  if (ready.supports.some(a => !manifest.actions.includes(a)) ||
      hello.required.some(a => !ready.supports.includes(a)) ||
      !hello.required.includes(call.action) ||
      (call.action === 'prepare' && !hello.required.includes(call.input.intent))) return 'unsupported';
  if (frames.length < 4) return 'order';
  let percent = 0, cancelled = false;
  for (const f of frames.slice(3, -1)) {
    if (cancelled) return 'order';
    if (f.type === 'cancel') cancelled = true;
    else if (f.type === 'progress' && f.percent >= percent) percent = f.percent;
    else return 'order';
  }
  const last = frames.at(-1);
  if (last.type === 'error') return cancelled && last.code !== 'cancelled' ? 'order' : 'error';
  if (cancelled || last.type !== 'result' || last.action !== call.action) return 'order';
  const {input, action} = call, {output} = last;
  if (input.artifact && output.sha256 && input.artifact.sha256 !== output.sha256)
    return 'receipt_mismatch';
  if (input.remote_id && input.remote_id !== output.remote_id) return 'receipt_mismatch';
  if (action === 'sync' && (input.revision !== output.revision || input.tree_sha256 !== output.tree_sha256))
    return 'snapshot_mismatch';
  if (action === 'run' && new Set(output.outputs.map(o => o.name)).size !== output.outputs.length)
    return 'duplicate_output';
  if (action === 'parse' && output.evidence.some(e =>
    e.attempt_id !== input.report.attempt_id || e.run_id !== input.report.run_id)) return 'foreign_attempt';
  return 'ok';
}

let count = 0;
function check(sample, expected, mutate = () => {}) {
  const copy = structuredClone(sample);
  mutate(copy.valid, copy.manifest);
  assert.equal(inspect(copy), expected, sample.manifest.identity.kind + ' / ' + expected);
  count++;
}

for (const sample of examples) {
  const {replace, frame, expect} = sample.invalid;
  check(sample, 'ok');
  check(sample, expect, f => { f[replace] = frame; });
  check(sample, 'wrong_identity', f => { f[1].identity.version = '1.0.1'; });
  check(sample, 'wrong_request', f => { f[4].request = '00000000-0000-4000-8000-000000000099'; });
  check(sample, 'incompatible', f => { f[0].wire = [2]; });
  check(sample, 'error', f => f.splice(1, 4, {type: 'error', request: f[0].request, code: 'incompatible'}));
  check(sample, 'unsupported', f => f[0].required.push('future.feature'));
  check(sample, 'invalid_manifest', (_, m) => m.permissions.pop());
  check(sample, 'invalid_frame', f => { f[2].input.env = {}; });
  check(sample, 'invalid_frame', f => { f[2].timeout_ms = 3600001; });
  check(sample, 'order', f => f.push(f.at(-1)));
  check(sample, 'order', f => f.splice(4, 0, {...f[3], percent: 40}));
  check(sample, 'order', f => f.splice(4, 0, {type: 'cancel', request: f[0].request, reason: 'deadline'}));
  check(sample, 'error', f => {
    const {request} = f[0];
    f.splice(4, 1, {type: 'cancel', request, reason: 'operator'}, {type: 'error', request, code: 'cancelled'});
  });
}
check(step, 'duplicate_output', f => f[4].output.outputs.push({...f[4].output.outputs[0], bytes: 42}));
check(report, 'invalid_frame', f => { f.at(-1).output.latest_green = true; });
check(source, 'invalid_manifest', (_, m) => m.permissions.push('receiver.write'));
check(delivery, 'ok', (f, m) => { m.actions.pop(); f[1].supports.pop(); });
check(delivery, 'invalid_manifest', (_, m) => m.actions.shift());

function example(sample, action, input, output) {
  check(sample, 'ok', f => {
    f[0].required = action === 'prepare' ? [action, input.intent] : [action];
    Object.assign(f[2], {action, input});
    Object.assign(f[4], {action, output});
  });
}
const {operation, ...target} = delivery.valid[2].input;
const op = {operation, ...target}, receipt = delivery.valid[4].output;
const known = {...op, remote_id: receipt.remote_id};
example(delivery, 'preview', target, {acceptable: true});
example(delivery, 'prepare', {...op, intent: 'publish'}, {prepared: true});
example(delivery, 'prepare', {...op, intent: 'rollback'}, {prepared: true});
check(delivery, 'unsupported', f => {
  f[0].required = ['prepare'];
  f[2].action = 'prepare';
  f[2].input.intent = 'rollback';
});
example(delivery, 'verify', known, {...receipt, verified: true});
example(delivery, 'rollback', known, receipt);
example(delivery, 'reconcile', op, {state: 'accepted', ...receipt});
example(delivery, 'reconcile', op, {state: 'absent'});
example(delivery, 'reconcile', op, {state: 'unknown'});
example(source, 'resolve', {source: 'assets', ref: 'main'}, source.valid[4].output);
console.log(count, 'static checks passed for four kinds and ten actions');
