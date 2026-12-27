// Configure only the ephemeral PSina test launcher, never application code.
import {readFileSync,writeFileSync} from 'node:fs';
import {join} from 'node:path';
import assert from 'node:assert/strict';
const root=process.argv[2],ip=process.env.LAN_IP;
function patch(file,pairs){
  const path=join(root,file);
  let src=readFileSync(path,'utf8');
  for(const [a,b] of pairs){assert.ok(src.includes(a),a);src=src.replace(a,b);}
  writeFileSync(path,src);
}
patch('examples/lab-cert.rs',[['"localhost",','"localhost", "psina.studio.test", "smelter.studio.test",']]);
patch('scripts/account-lab.mjs',[
  ["const host=oidc?'127.0.0.4':'127.0.0.1';","const host='"+ip+"';"],
  ["listen:host+':0', server_name:host","listen:host+':8443', server_name:'psina.studio.test'"],
  ["adapter_listen:host+':0'","adapter_listen:host+':8444'"],
  ["!/^127\\.0\\.0\\.[14]:\\d+$/.test(listening)","listening!==host+':8443'"],
  ["!/^127\\.0\\.0\\.[14]:\\d+$/.test(adapter_listening)","adapter_listening!==host+':8444'"],
  ["base = 'https://' + listening","base = 'https://psina.studio.test:8443'"],
  ["adapterBase = 'https://' + adapter_listening","adapterBase = 'https://psina.studio.test:8444'"]
]);
