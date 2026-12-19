import {active, type Run} from './api.ts';

// include_active returns every live run, but only the latest 200 completed
// or active entries are guaranteed to appear on the next poll. Resolve the
// final status of older jobs as they leave the active set.
export async function reconcile(
  previous: Run[], older: Run[], list: Run[], lookup: (id: string) => Promise<Run>,
) {
  const known = new Map(previous.map(run => [run.run_id, run]));
  const updates = new Map(list.map(run => [run.run_id, run]));
  // A delayed history page can still list a job that has since finished.
  const missing = previous.filter(run => active(run.status) && !updates.has(run.run_id));
  for (const run of older) {
    if (active(run.status) && !known.has(run.run_id) && !updates.has(run.run_id)) missing.push(run);
  }
  const changes = [...list];
  // Bound concurrent status requests if a batch of jobs finishes at once.
  for (let i=0; i<missing.length; i+=6) {
    const finished = await Promise.all(missing.slice(i,i+6).map(run => lookup(run.run_id)));
    for (const run of finished) {
      updates.set(run.run_id, run);
      if (known.has(run.run_id)) changes.push(run);
    }
  }
  const alerts = changes.reverse().filter(run =>
    !active(run.status) && known.get(run.run_id)?.status !== run.status);
  return {updates, alerts};
}

// Merge against the latest pages after awaiting status requests. Load earlier
// runs may have appended a page while those requests were in flight.
export function mergeHistory(previous: Run[], older: Run[], list: Run[], updates: Map<string, Run>) {
  if (!older.length) return older;
  const keep = new Set(older.map(run => run.run_id));
  const recent = new Set(list.slice(0,200).map(run => run.run_id));
  const displaced = previous.slice(0,200).filter(run => !recent.has(run.run_id) && !keep.has(run.run_id));
  return [...displaced, ...older].map(run => updates.get(run.run_id) ?? run);
}

// Pipeline details return current attempts first, followed by earlier ones.
export function attempts(runs: Run[]) {
  const jobs = new Set<string>();
  return runs.map(run => {
    const previous = jobs.has(run.job_id);
    jobs.add(run.job_id);
    return {run, previous};
  });
}
