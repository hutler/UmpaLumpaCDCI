import {tokenMessage, type RunFile} from './api.ts';

export const maxBrowserBytes = 128 * 1024 * 1024;
export const isDump = (path:string) => /\.(dmp|dump|mdmp|core)$/i.test(path);

export async function verifyArtifact(
  file: RunFile, response: Response, signal: AbortSignal, progress: (received:number)=>void,
) {
  function reject(message:string): never {
    void response.body?.cancel().catch(()=>{});
    throw Error(message);
  }
  signal.throwIfAborted();
  if (response.status===401) reject(tokenMessage);
  if (response.status===403) reject('Your role does not allow this download.');
  if (response.status===404 || response.status===410) reject('Artifact unavailable or removed.');
  if (!response.ok || !response.body) return reject('Artifact unavailable. The server could not verify the file.');
  if (!Number.isSafeInteger(file.size) || file.size<0 || file.size>maxBrowserBytes ||
      response.headers.get('content-length')!==String(file.size) ||
      response.headers.get('x-smelter-sha256')!==file.sha256) reject('Server metadata differs from this attempt.');
  const bytes=new Uint8Array(file.size);
  const reader=response.body.getReader();
  let received=0;
  try {
    progress(0);
    for (;;) {
      const {value,done}=await reader.read();
      signal.throwIfAborted();
      if (done) break;
      if (value.length > bytes.length-received) throw Error('Unexpected artifact size.');
      bytes.set(value,received);
      received+=value.length;
      progress(received);
    }
  } catch(e) {
    await reader.cancel().catch(()=>{});
    throw e;
  } finally { reader.releaseLock(); }
  if (received!==file.size) throw Error('Incomplete file. Nothing saved.');
  const sha=await crypto.subtle.digest('SHA-256',bytes);
  signal.throwIfAborted();
  const actual=Array.from(new Uint8Array(sha),b=>b.toString(16).padStart(2,'0')).join('');
  if (actual!==file.sha256) throw Error('SHA-256 mismatch. Nothing saved.');
  return new Blob([bytes],{type:'application/octet-stream'});
}
