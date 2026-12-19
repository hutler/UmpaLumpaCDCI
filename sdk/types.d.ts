/** Author-facing API for the synchronous JS profile of wire v1. */
export type Kind = 'source' | 'step' | 'report' | 'delivery'
export interface Identity { id: string; version: string; sha256: string; kind: Kind }
export interface Artifact { run_id: string; attempt_id: string; sha256: string; bytes: number }
export type Progress = (percent: number, stage: 'reading' | 'processing' | 'writing' | 'checking') => void
export type Action<Input, Resource, Output> =
  (input: Readonly<Input>, resource: Readonly<Resource>, progress: Progress) => Output
export interface Snapshot { revision: string; tree_sha256: string }
export interface Source {
  resolve: Action<{source: string; ref: string}, Snapshot, Snapshot>
  sync: Action<Snapshot & {source: string; run_id: string; attempt_id: string}, Snapshot, Snapshot>
}
export interface Step {
  run: Action<{run_id: string; attempt_id: string; recipe: string; input: Artifact},
    {text: string}, {exit_code: number; files: Record<string, string>}>
}
export interface Report {
  parse: Action<{report: Artifact}, {text: string},
    {passed: number; failed: number; skipped: number; evidence: [Artifact]}>
}
export interface Preview {
  artifact: Artifact; target: string; scope: string; assignment: string; profile: string
}
export type Operation = Preview & {operation: string}
export interface Receipt { remote_id: string; sha256: string }
type Empty = Record<string, never>
export interface Delivery {
  preview: Action<Preview, Empty, {acceptable: boolean}>
  prepare: Action<Operation & {intent: 'publish'}, Empty, {prepared: true}>
  publish: Action<Operation, Empty, Receipt>
  verify: Action<Operation & {remote_id: string}, Receipt, Receipt & {verified: boolean}>
  reconcile: Action<Operation, Receipt | {remote_id: null; sha256: null},
    ({state: 'accepted'} & Receipt) | {state: 'absent' | 'unknown'}>
}
