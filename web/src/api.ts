export type Status = 'queued' | 'running' | 'cancelling' | 'succeeded' | 'failed' | 'cancelled' | 'lost';

export interface Run {
  run_id: string;
  command: string[];
  status: Status;
  exit_code: number | null;
  reason: string | null;
  created_at: number;
}

export interface LogChunk {
  text: string;
  next: number;
  eof: boolean;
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
    const response = await fetch('/api/v1/runs' + path, {
      method,
      body,
      headers: {
        Authorization: 'Bearer ' + token,
        ...(body && { 'Content-Type': 'application/json' }),
      },
      cache: 'no-store',
      redirect: 'error',
      signal: AbortSignal.timeout(15000),
    });
    if (response.status === 401 || response.status === 403) throw Error('Access denied. Check the administrator token.');
    if (!response.ok) throw Error((await response.text()) || response.statusText);
    return response.json();
  }

  return {
    list: () => request<Run[]>(''),
    status: (id: string) => request<Run>('/' + id),
    logs: (id: string, offset: number) => request<LogChunk>('/' + id + '/log?offset=' + offset),
    cancel: (id: string) => request<Run>('/' + id + '/cancel', 'POST'),
    start: (command: string[]) => request<Run>('', 'POST', JSON.stringify({ command })),
  };
}
