// Operator-only process boundary for the trusted PSina F14 adapter. Never
// expose call() to a browser, a user-supplied script or an HTTP dispatcher.
import {spawn} from 'node:child_process';
import {isAbsolute} from 'node:path';
import {createInterface} from 'node:readline';

export async function openSmelterHost(binary,data) {
  if (!isAbsolute(binary) || !isAbsolute(data)) throw Error('Expected absolute Smelter paths');
  const env=Object.fromEntries(Object.entries(process.env)
    .filter(([name])=>/^(home|userprofile|systemroot|windir|temp|tmp|tmpdir|localappdata|path|lode_config_dir|lode_server|lode_token_file)$/i.test(name)));
  const child=spawn(binary,['psina-stdio',data],{
    env,windowsHide:true,stdio:['pipe','pipe','ignore']
  });
  const exit=new Promise(resolve=>{
    child.once('error',()=>resolve(-1));
    child.once('close',code=>resolve(code));
  });
  child.stdin.on('error',()=>{});
  const lines=createInterface({input:child.stdout,crlfDelay:Infinity})[Symbol.asyncIterator]();
  let end=Promise.resolve(), closed=false;
  const unavailable=()=>Object.assign(Error('Smelter host unavailable'),{code:'unavailable'});
  function call(body) {
    if (closed) return Promise.reject(unavailable());
    const frame=JSON.stringify(body)+'\n';
    if (Buffer.byteLength(frame)>32768) return Promise.reject(unavailable());
    const result=end.then(async()=>{
      // A timeout cannot be retried on the same stream. The previous request
      // might have committed. Let PSina reconcile by its original request id.
      const timer=setTimeout(()=>child.kill(),30000);
      try {
        if (!child.stdin.writable) throw unavailable();
        child.stdin.write(frame);
        const line=await lines.next();
        if (line.done) throw unavailable();
        const reply=JSON.parse(line.value);
        if (reply.ok!==true) throw Object.assign(Error('Smelter denied'),{code:'denied'});
        return reply.data;
      } finally { clearTimeout(timer); }
    });
    end=result.catch(()=>{});
    return result;
  }
  async function close() {
    closed=true;
    await end;
    child.stdin.end();
    if (await exit!==0) throw unavailable();
  }
  try {
    const {protocol,format,version}=await call({op:'protocol'});
    if (protocol!==1 || format!==1) throw unavailable();
    return Object.freeze({call,close,protocol,version});
  } catch {
    child.kill();
    await exit;
    throw unavailable();
  }
}
