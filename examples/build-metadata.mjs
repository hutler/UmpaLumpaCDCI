// Local projection for review with a downstream integrator. Never sends data.
import {readFileSync} from 'node:fs';

export function metadata(pipeline, game, assignment, testMode = null) {
  const {run_id, attempt_id, sha256} = assignment;
  const run = pipeline.runs.find(r => r.run_id === run_id && r.attempt_id === attempt_id);
  if (!run_id || !attempt_id || !run || run.status !== 'succeeded' ||
      game.run_id !== run_id || game.attempt_id !== attempt_id || game.verdict !== 'passed' ||
      !/^[a-f0-9]{64}$/.test(sha256) || game.build.sha256 !== sha256 ||
      game.build.size !== assignment.size || !Number.isSafeInteger(assignment.size) ||
      assignment.size <= 0 || !assignment.available) {
    throw Error('Expected the same available package and successful attempt in all three records');
  }
  return {
    run_id, attempt_id, sha256, size: assignment.size,
    engine: game.build.engine || null,
    compiler: game.build.compiler || null,
    sdk: game.build.sdk || null,
    test_mode: testMode || null,
    sources: pipeline.plan.sources.map(({kind, path, revision, shelf}) => ({
      kind, path, revision: revision || null,
      ...(shelf ? {shelf: {id: shelf.id, version: shelf.version}} : {}),
    })),
  };
}

if (import.meta.main) {
  const [details, game, assignment, mode] = process.argv.slice(2);
  const read = file => JSON.parse(readFileSync(file, 'utf8'));
  console.log(JSON.stringify(metadata(read(details), read(game), read(assignment), mode), null, 2));
}
