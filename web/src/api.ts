export type Status = 'queued' | 'running' | 'cancelling' | 'succeeded' | 'failed' | 'cancelled' | 'lost';

export interface Run {
  run_id: string;
  pipeline_id?: string;
  name?: string;
  agent_id?: string;
  command: string[];
  status: Status;
  exit_code: number | null;
  reason: string | null;
  created_at: number;
}

export interface Artifact {
  path: string;
  size: number;
  sha256: string;
}

export interface Snapshot {
  config_hash: string;
  isolated?: boolean;
  engine?: {run_id: string, path: string, sha256: string};
  sources: {
    kind: string, branch: string, revision: string, path: string,
    pr?: {number: number, base: string, head: string, tree: string},
    shelf?: {id: number, version: number},
  }[];
}

export interface LogChunk {
  text: string;
  next: number;
  eof: boolean;
}

export interface Access {role: 'reader'|'operator'|'publisher'|'admin'; ai: boolean}
export interface Project {name: string; publish: boolean}
export interface Preview {before: string; after: string; expires: number; signature: string}
export interface Answer {hypothesis: string; remaining_requests: number; preview?: Preview}
interface Evidence {log_line: number; web_url: string; offset: number}
export interface Report {
  project: string | null;
  baseline_run_id: string | null;
  truncated: boolean;
  baseline_truncated: boolean;
  log_missing: boolean;
  errors: (Evidence & {
    tool: string; severity: string; code: string | null; message: string;
    file: string | null; line: number | null; column: number | null;
    is_new: boolean | null; count: number;
  })[];
  changes: {path: string; kind: string; from: string | null; to: string | null}[];
  tests: (Evidence & {name: string; status: string})[];
  metrics: {error_count: number; warning_count: number; duration_ms: number | null;
    tests_passed: number; tests_failed: number; tests_skipped: number};
}

export function active(status: Status) {
  return status === 'queued' || status === 'running' || status === 'cancelling';
}

export function parseCommand(value: string) {
  const args: unknown = JSON.parse(value);
  if (!Array.isArray(args) || args.some(arg => typeof arg !== 'string') || !args[0]?.trim()) {
    throw Error('Use a JSON array with a program and string arguments.');
  }
  return args as string[];
}

export function commandText(run: Run) {
  return run.command.map(arg => !arg || /\s|"/.test(arg) ? JSON.stringify(arg) : arg).join(' ');
}

export function client(token: string) {
  async function request<T>(path: string, method = 'GET', body?: string): Promise<T> {
    const response = await fetch('/api/v1/' + path, {
      method,
      body,
      headers: {
        Authorization: 'Bearer ' + token,
        ...(body && { 'Content-Type': 'application/json' }),
      },
      cache: 'no-store',
      redirect: 'error',
      signal: AbortSignal.timeout(path.endsWith('/ask') ? 100000 : 30000),
    });
    if (response.status === 401 || response.status === 403) throw Error('Access denied. Check your token and permissions.');
    if (!response.ok) throw Error((await response.text()) || response.statusText);
    return response.json();
  }

  return {
    access: () => request<Access>('access'),
    projects: () => request<Project[]>('projects'),
    build: (name: string) => request<{runs: Run[]}>('projects/' + encodeURIComponent(name) + '/start', 'POST'),
    report: (id: string) => request<Report>('runs/' + id + '/diagnostics'),
    ask: (id: string, question: string, yaml: boolean) =>
      request<Answer>('runs/' + id + '/ask', 'POST', JSON.stringify({question, yaml})),
    apply: (name: string, preview: Preview) =>
      request<{sha256: string}>('projects/' + encodeURIComponent(name) + '/apply', 'POST', JSON.stringify({preview, confirm: true})),
    list: () => request<Run[]>('runs'),
    status: (id: string) => request<Run>('runs/' + id),
    logs: (id: string, offset: number) => request<LogChunk>('runs/' + id + '/log?offset=' + offset),
    artifacts: (id: string) => request<Artifact[]>('runs/' + id + '/artifacts'),
    snapshot: async (id: string) => (await request<{plan: Snapshot}>('pipelines/' + id)).plan,
    cancel: (id: string) => request<Run>('runs/' + id + '/cancel', 'POST'),
    start: (command: string[]) => request<Run>('runs', 'POST', JSON.stringify({ command })),
  };
}
