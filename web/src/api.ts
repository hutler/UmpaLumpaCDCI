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

export interface GameReport {
  run_id: string; attempt_id: string;
  build: {package: string; size: number; sha256: string; engine: string; compiler: string;
    os: string; cpu: string; gpu: string; driver: string; sdk: string};
  scene: {scene: string; camera: string; time_ms: number; seed: number; settings: string};
  result: {status: string; max_bytes: number|null; max_frame_ms: number|null; max_diff: number|null};
  junit: {passed: number; failed: number; skipped: number; failures: string[]};
  screenshot: Artifact|null; dump: Artifact|null;
  performance: {samples: number; warmup: number; median_ms: number|null; delta_ms: number|null; comparable: boolean};
  baseline: {run_id: string; sha256: string; size: number; median_ms: number|null; screenshot: Artifact|null}|null;
  comparison_reason: string|null;
  visual: {changed_pixels: number; total_pixels: number; diff: number; focus_x: number|null}|null;
  verdict: 'passed'|'failed'; violations: string[];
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
export const channels = {
  'latest-green':'Latest Green', development:'Development', qa:'QA', playtest:'Playtest',
  'release-candidate':'Release Candidate',
} as const;
export type Channel = keyof typeof channels;
export interface Delivery {
  id: string; project: string; channel: Channel; action:'assign'|'rollback'|'clear'|'auto';
  run_id: string; attempt_id: string; pipeline_id: string; package: string; sha256: string;
  size: number; active: boolean; available: boolean; created_at: number; actor: string;
}
export type Change = {
  project:string; channel:Channel; expected_id:string|null; request_id:string; confirm:true;
} & ({action:'assign';run_id:string;sha256:string}|{action:'rollback';target_id:string}|{action:'clear'});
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
    deliveries: (project: string) => request<Delivery[]>('channels?project=' + encodeURIComponent(project)),
    change: (change: Change) => request<Delivery>('channels','POST',JSON.stringify(change)),
    channelFile: async (item: Delivery) => {
      const res = await fetch('/api/v1/channels/' + encodeURIComponent(item.id) + '/download', {
        headers: {Authorization:'Bearer ' + token}, redirect:'error', cache:'no-store',
        signal: AbortSignal.timeout(7200000),
      });
      if (!res.ok || res.headers.get('x-smelter-sha256') !== item.sha256 ||
          Number(res.headers.get('content-length')) !== item.size) throw Error('Package unavailable or changed');
      const blob = await res.blob();
      if (blob.size !== item.size) throw Error('Incomplete package');
      // Avoid loading multi-gigabyte packages into the JS heap. The server
      // rehashes the complete file before streaming even for large transfers.
      if (item.size <= 128*1024*1024) {
        const digest = await crypto.subtle.digest('SHA-256', await blob.arrayBuffer());
        const hash = Array.from(new Uint8Array(digest), b => b.toString(16).padStart(2,'0')).join('');
        if (hash !== item.sha256) throw Error('Package checksum mismatch');
      }
      return blob;
    },
    projects: () => request<Project[]>('projects'),
    build: (name: string) => request<{runs: Run[]}>('projects/' + encodeURIComponent(name) + '/start', 'POST'),
    report: (id: string) => request<Report>('runs/' + id + '/diagnostics'),
    game: (id: string) => request<GameReport>('runs/' + id + '/game'),
    screenshot: async (id: string, file: Artifact) => {
      if (file.path !== 'screen.png' || file.size > 64*1024*1024) throw Error('Invalid screenshot');
      const res = await fetch('/api/v1/runs/' + encodeURIComponent(id) + '/artifact?path=screen.png', {
        headers: {Authorization:'Bearer ' + token}, redirect:'error', cache:'no-store',
        signal: AbortSignal.timeout(30000),
      });
      if (!res.ok || res.headers.get('x-smelter-sha256') !== file.sha256 ||
          Number(res.headers.get('content-length')) !== file.size) throw Error('Screenshot unavailable or changed');
      const bytes = await res.arrayBuffer();
      if (bytes.byteLength !== file.size) throw Error('Incomplete screenshot');
      return new Blob([bytes], {type:'image/png'});
    },
    ask: (id: string, question: string, yaml: boolean) =>
      request<Answer>('runs/' + id + '/ask', 'POST', JSON.stringify({question, yaml})),
    apply: (name: string, preview: Preview) =>
      request<{sha256: string}>('projects/' + encodeURIComponent(name) + '/apply', 'POST', JSON.stringify({preview, confirm: true})),
    list: (before?:string) => request<Run[]>('runs?limit=200&' +
      (before ? 'before='+encodeURIComponent(before) : 'include_active=true')),
    status: (id: string) => request<Run>('runs/' + id),
    logs: (id: string, offset: number) => request<LogChunk>('runs/' + id + '/log?offset=' + offset),
    artifacts: (id: string) => request<Artifact[]>('runs/' + id + '/artifacts'),
    snapshot: async (id: string) => (await request<{plan: Snapshot}>('pipelines/' + id)).plan,
    cancel: (id: string) => request<Run>('runs/' + id + '/cancel', 'POST'),
    start: (command: string[]) => request<Run>('runs', 'POST', JSON.stringify({ command })),
  };
}
