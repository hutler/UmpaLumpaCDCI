export type Status = 'queued' | 'running' | 'cancelling' | 'succeeded' | 'failed' | 'cancelled' | 'lost';

export interface Accelerator {
  provider: string;
  profile: string;
  mode: 'prefer' | 'required';
  pin?: {wire:number; version:string; sha256:string};
}

export interface Run {
  project?: string;
  accelerator?: Accelerator;
  acceleration?: {started:boolean; fallback:boolean; duration_ms:number; incomplete:boolean;
    local:number|null; remote:number|null; retried:number|null; cached:number|null};
  run_id: string;
  job_id: string;
  attempt_id: string | null;
  pipeline_id?: string;
  name?: string;
  agent_id?: string;
  command: string[];
  status: Status;
  exit_code: number | null;
  reason: string | null;
  created_at: number;
}

export interface Pipeline {
  project?: string;
  pipeline_id: string;
  status: Status;
  plan: Snapshot;
  runs: Run[];
}

export interface Pin {kind:string; id:string; version:string; sha256:string}

interface TargetPin {project:string; target:string; pin:Pin}
export interface Inventory {
  server: {identity:Pin; enabled:boolean; previous:Pin[]; archived:Pin[]}[] | null;
  projects: {project:string; modules:{kind:string;id:string;pin:Pin|null}[]|null}[];
  agents: {id:string; online:boolean; revoked:boolean; draining:boolean; wire:number|null;
    modules:Pin[]; status:string|null; snapshot:boolean}[];
  history: {project:string|null; pin:Pin; count:number; latest:string; available:boolean}[];
  jobs: {project:string|null; name:string; status:string; run_id:string; pins:Pin[];
    agents:{compatible:number; reason:string|null}; available:boolean}[];
  publisher: {inventory:string; targets:TargetPin[]; deliveries:(TargetPin & {operation:string;status:string})[]};
  guidance:string;
}

export interface Queue {
  agents: {id:string; busy:boolean; isolation:boolean; os:string; labels:string[];
    last_seen_ms?:number|null;
    draining?:boolean; ready_to_stop?:boolean; attempt_id?:string|null}[];
  offline_agents?: {id:string; last_seen_ms:number|null; draining:boolean; revoked:boolean}[];
  offline_total?: number;
  waiting: {run_id:string; project?:string; wait_ms:number; reasons:string[]; extension_wire?:number;
    accelerator?: Accelerator;
    disk?: {agent_id:string; required_mb:number; available_mb:number|null; measured_at_ms:number|null};
    extension_agent_id?:string; missing_extensions?:Pin[]}[];
}

export interface Artifact {
  path: string;
  size: number;
  sha256: string;
}
export interface RunFile extends Artifact {
  run_id: string;
  attempt_id: string;
}
export interface Actions {cancel:boolean;retry:boolean;publish:boolean;limited:boolean;unavailable_pin?:Pin}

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

export interface ExtensionReport {
  identity: {id:string; version:string; sha256:string};
  artifact:string;
  result:{passed:number; failed:number; skipped:number; evidence:{run_id:string; attempt_id:string; sha256:string; bytes:number}[]};
}

export interface Snapshot {
  jobs?:Record<string,{
    step?:{extension:string; recipe:string; pin?:Pin};
    report?:{artifact:string; extension:string; pin?:Pin};
  }>;
  config_hash: string;
  isolated?: boolean;
  engine?: {run_id: string, path: string, sha256: string};
  sources: {
    kind: string, branch: string, revision: string, path: string,
    pin?:Pin, tree_sha256?:string,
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
export interface DeliveryPage {items:Delivery[]; next:string|null}
export const localPackageLimit = 128 * 1024 * 1024;
interface DeliveryExtension {
  identity:{id:string; version:string; sha256:string; kind:'delivery'};
  scope:string;
}
export interface Destination {
  extension?:DeliveryExtension;
  id:string; label:string; project:string; provider:string; destination:string;
  fingerprint:string; rollback:boolean;
}
export interface TargetState {
  created_at:number|null; last_seen:number|null; reason:string|null; phase:string|null;
  run_id:string|null; attempt_id:string|null;
  target:Destination; status:string; remote_id:string|null; assignment:string|null; operation:string|null;
}
export interface Deployments {
  delivery_version:number;
  revision:string; assignment:string|null; sha256:string|null; action:string|null; targets:TargetState[];
}
export interface DeliveryEvent {
  extension?:DeliveryExtension;
  seq:number; target:string; assignment:string; operation:string; status:string;
  actor:string; created_at:number; remote_id:string|null; reason:string|null; phase:string|null;
  run_id:string; attempt_id:string; sha256:string;
}
export interface HistoryFilter {target:string; assignment:string; operation:string}
export interface HistoryPage {items:DeliveryEvent[];next:number|null}
export interface ChannelSnapshot {heads:Delivery[]; history:DeliveryPage; green:DeliveryPage}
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

export class MigrationConfirmation extends Error {}
export class ConflictError extends Error {}
export class ForbiddenError extends Error {}
export class LimitError extends Error {}
export const limitMessage = 'Three submissions reached for this snapshot or retry chain. Use a changed revision or plan, or contact the administrator.';
export const tokenMessage = 'Token invalid or expired. Sign in with a valid token.';

export function staleReview(change: Change, head: Delivery | undefined, conflict: boolean) {
  return conflict || change.expected_id !== (head?.id ?? null);
}

export function client(token: string, session?: {signal: AbortSignal; expired: () => void}) {
  // The list may need to resolve the same disappearing active run as the
  // detail pane. A pending point read is shared, never a cached status.
  const statuses = new Map<string,Promise<Run>>();
  function deadline(ms:number, cancel?:AbortSignal) {
    const signals=[AbortSignal.timeout(ms)];
    if (cancel) signals.push(cancel);
    if (session) signals.push(session.signal);
    return AbortSignal.any(signals);
  }
  // All reads and writes, including streamed files, share the login lifetime.
  async function send(path:string, signal:AbortSignal, method='GET', body?:string) {
    signal.throwIfAborted();
    const response = await fetch('/api/v1/' + path, {
      method,
      body,
      headers: {
        Authorization: 'Bearer ' + token,
        ...(body && { 'Content-Type': 'application/json' }),
      },
      cache: 'no-store',
      redirect: 'error',
      signal,
    });
    signal.throwIfAborted();
    if (response.status === 401) {
      session?.expired();
      throw Error(tokenMessage);
    }
    if (response.status === 403 && path.includes('/start')) {
      const reason = await response.text();
      if (reason.startsWith('project publication policy mismatch.')) throw Error(reason);
    }
    if (response.status === 403) throw new ForbiddenError('Your role does not allow this action.');
    return response;
  }
  async function request<T>(path: string, method = 'GET', body?: string, signal?: AbortSignal): Promise<T> {
    const response = await send(path,deadline(path.endsWith('/ask') ? 100000 : 30000,signal),method,body);
    if (response.status === 429 && /\/(start|retry)(\?|$)/.test(path)) throw new LimitError(limitMessage);
    if (response.status >= 500) throw Error('Server error. Check server availability and recent runs.');
    if (response.status === 412 && path.includes('/start?')) throw new MigrationConfirmation(await response.text());
    if (response.status === 409) throw new ConflictError((await response.text()) || response.statusText);
    if (!response.ok) throw Error((await response.text()) || response.statusText);
    return response.json();
  }

  return {
    downloadUrl(blob:Blob) {
      const signal=session?.signal;
      signal?.throwIfAborted();
      const url=URL.createObjectURL(blob);
      function release() {
        clearTimeout(timer);
        signal?.removeEventListener('abort',release);
        URL.revokeObjectURL(url);
      }
      const timer=setTimeout(release,60000);
      signal?.addEventListener('abort',release,{once:true});
      return url;
    },
    access: () => request<Access>('access'),
    deliveries: (project: string, signal?: AbortSignal) =>
      request<Delivery[]>('channels?project=' + encodeURIComponent(project), 'GET', undefined, signal),
    channelSnapshot: (project:string, channel:Channel, before:string|undefined, greenBefore:string|undefined, signal:AbortSignal) => {
      const query=new URLSearchParams({project,channel,limit:'25',snapshot:'true'});
      if (before) query.set('before',before);
      if (greenBefore) query.set('green_before',greenBefore);
      return request<ChannelSnapshot>('channels?'+query,'GET',undefined,signal);
    },
    deployments: (project:string,signal:AbortSignal) =>
      request<Deployments>('deployments?project='+encodeURIComponent(project),'GET',undefined,signal),
    deploymentHistory: (project:string,filter:HistoryFilter,before:number|undefined,signal:AbortSignal)=>{
      const query=new URLSearchParams({project,limit:'20'});
      for(const [key,value] of Object.entries(filter)) if(value.trim()) query.set(key,value.trim());
      if(before) query.set('before',String(before));
      return request<HistoryPage>('deployments/history?'+query,'GET',undefined,signal);
    },
    approve: (project:string,item:Delivery,revision:string,states:TargetState[],request_id:string) =>
      request('deployments','POST', JSON.stringify({action:'approve',project,assignment:item.id,
        sha256:item.sha256,revision,targets:states.map(s=>s.target.id),request_id,
        expected:Object.fromEntries(states.map(s=>[s.target.id,s.operation])),confirm:true})),
    inventory: () => request<Inventory>('extensions','GET'),
    queue: (signal?: AbortSignal) => request<Queue>('queue', 'GET', undefined, signal),
    change: (change: Change) => request<Delivery>('channels','POST',JSON.stringify(change)),
    channelFile: async (item: Delivery, cancel?:AbortSignal, progress?:(bytes:number)=>void) => {
      const signal=deadline(7200000,cancel);
      const res = await send('channels/' + encodeURIComponent(item.id) + '/download',signal);
      if (!res.ok || !res.body || res.headers.get('x-smelter-sha256') !== item.sha256 ||
          res.headers.get('content-length') !== String(item.size)) {
        await res.body?.cancel().catch(()=>{});
        throw Error('Package unavailable or changed');
      }
      let received=0;
      const body=res.body.pipeThrough(new TransformStream<Uint8Array,Uint8Array>({
        transform(chunk,stream) {
          received+=chunk.byteLength;
          if (received>item.size) throw Error('Unexpected package size');
          progress?.(received);
          stream.enqueue(chunk);
        },
      }),{signal});
      const blob = await new Response(body).blob();
      signal.throwIfAborted();
      if (blob.size !== item.size) throw Error('Incomplete package');
      // Avoid loading multi-gigabyte packages into the JS heap. The server
      // rehashes the complete file before streaming even for large transfers.
      if (item.size <= localPackageLimit) {
        const digest = await crypto.subtle.digest('SHA-256', await blob.arrayBuffer());
        signal.throwIfAborted();
        const hash = Array.from(new Uint8Array(digest), b => b.toString(16).padStart(2,'0')).join('');
        if (hash !== item.sha256) throw Error('Package checksum mismatch');
      }
      return blob;
    },
    projects: () => request<Project[]>('projects'),
    build: (name: string, publish=false, confirmMigration=false) => request<Pipeline>('projects/' + encodeURIComponent(name) + '/start?confirm_migration=' + confirmMigration + (publish ? '&confirm_publish=true' : ''), 'POST'),
    retry: (id:string, publish:boolean) => request<Pipeline>('pipelines/' + id + '/retry' + (publish ? '?confirm_publish=true' : ''), 'POST'),
    actions: (id:string, signal:AbortSignal) => request<Actions>('runs/' + id + '/actions','GET',undefined,signal),
    artifact: (file:RunFile, signal:AbortSignal) => send('runs/' + encodeURIComponent(file.run_id) + '/artifact?path=' + encodeURIComponent(file.path),deadline(7200000,signal)),
    report: (id: string) => request<Report>('runs/' + id + '/diagnostics'),
    game: (id: string) => request<GameReport>('runs/' + id + '/game'),
    screenshot: async (id: string, file: Artifact) => {
      if (file.path !== 'screen.png' || file.size > 64*1024*1024) throw Error('Invalid screenshot');
      const res = await send('runs/' + encodeURIComponent(id) + '/artifact?path=screen.png',deadline(30000));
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
    list: (before?:string, signal?:AbortSignal) => request<Run[]>('runs?limit=200&' +
      (before ? 'before='+encodeURIComponent(before) : 'include_active=true'),'GET',undefined,signal),
    status: (id: string) => {
      const pending=statuses.get(id);
      if (pending) return pending;
      const read=request<Run>('runs/' + id).finally(()=>statuses.delete(id));
      statuses.set(id,read);
      return read;
    },
    logs: (id: string, offset: number, signal?:AbortSignal) => request<LogChunk>('runs/' + id + '/log?offset=' + offset,'GET',undefined,signal),
    extensionReport: (id:string, attempt:string, signal:AbortSignal) =>
      request<ExtensionReport>('runs/'+id+'/extension-report?attempt_id='+encodeURIComponent(attempt),'GET',undefined,signal),
    artifacts: (id: string, signal?:AbortSignal) => request<RunFile[]>('runs/' + id + '/artifacts','GET',undefined,signal),
    pipeline: (id: string, signal?:AbortSignal) => request<Pipeline>('pipelines/' + id,'GET',undefined,signal),
    cancel: (id: string) => request<Run>('runs/' + id + '/cancel', 'POST'),
    start: (command: string[]) => request<Run>('runs', 'POST', JSON.stringify({ command })),
  };
}
