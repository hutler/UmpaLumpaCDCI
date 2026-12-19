import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';

// Generate private test registries without starting thousands of worker processes.
// The runtime must still verify every manifest, version and module digest.
export function registry(kind, count, size=0) {
  const {manifest}=JSON.parse(readFileSync(new URL('../../docs/extensions/v1/'+kind+'.json',import.meta.url)));
  const module=readFileSync(new URL('../../sdk/examples/'+kind+'.js',import.meta.url),'utf8').padEnd(size);
  const sha256=createHash('sha256').update(module).digest('hex');
  const versions=Array.from({length:count},(_,i)=>({
    manifest:{...manifest,identity:{...manifest.identity,version:'1.0.'+i,sha256}},module,
  }));
  return JSON.stringify({[manifest.identity.id]:{enabled:true,current:versions.pop(),history:versions}});
}
