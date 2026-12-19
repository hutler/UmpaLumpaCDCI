// Apply these same guest implementations to the SDK and the actual Rust roles.
export const wrongRevision =
  'extension.resolve = (_, snapshot) => ({...snapshot, revision:"other"})'
export const forgedReceipts = [
  'extension.publish = i => ({remote_id:"foreign", sha256:i.artifact.sha256})',
  'extension.publish = i => ({remote_id:i.operation, sha256:"0".repeat(64)})',
]
// U+044F takes two bytes. A trailing ASCII byte crosses the 16 KiB boundary.
export const textLimit = 'const extension = {run(){return {exit_code:0,files:{result:"я".repeat(8192)}}}}'
export const textOver = textLimit.replace('repeat(8192)', 'repeat(8192)+"a"')
export const frameOver = 'const extension = {run(){return {exit_code:0,files:Object.fromEntries(' +
  '["one","two","three","four"].map(k=>[k,"x".repeat(16384)]))}}}'
