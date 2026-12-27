import {ForbiddenError,type LogChunk} from './api.ts';

// Each resource owns its clock. A read schedules its successor only after
// completion, and changing the selected attempt aborts the entire group.
export function follow<T>(
  signal:AbortSignal, read:()=>Promise<T>,
  accept:(value:T)=>number|undefined|Promise<number|undefined>,
  reject:(error:unknown)=>void,
) {
  let timer:ReturnType<typeof setTimeout>;
  signal.addEventListener('abort',()=>clearTimeout(timer),{once:true});
  async function next() {
    if (signal.aborted) return;
    let delay:number|undefined;
    try {
      const value=await read();
      if (signal.aborted) return;
      delay=await accept(value);
    } catch (e) {
      if (signal.aborted) return;
      reject(e);
      if (!(e instanceof ForbiddenError)) delay=2000;
    }
    if (!signal.aborted && delay!==undefined) timer=setTimeout(next,delay);
  }
  void next();
}

export function followLog(
  signal:AbortSignal, terminal:()=>boolean,
  read:(offset:number)=>Promise<LogChunk>,
  render:(text:string)=>Promise<void>, reject:(error:unknown)=>void,
) {
  let offset=0;
  follow(signal,async()=>{
    // A terminal status received during an EOF read could have overtaken
    // the final write. Always drain once more after observing termination.
    const final=terminal();
    return {final,chunk:await read(offset)};
  },async ({final,chunk})=>{
    await render(chunk.text);
    offset=chunk.next;
    return !chunk.eof ? 0 : final ? undefined : 150;
  },reject);
}

export function tail(log:string, max=500000) {
  const start=Math.max(0,log.length-max);
  // Never start the visible tail halfway through a Unicode surrogate pair.
  const unit=log.charCodeAt(start);
  return log.slice(start+Number(unit>=0xdc00 && unit<=0xdfff));
}

// A single long unbroken line can take seconds to wrap in Chromium. Give
// the layout engine independent blocks without inserting any characters.
export function blocks(text:string) {
  const result:string[]=[];
  let start=0,line=0;
  for (let i=0;i<text.length;i++) {
    if (text.charCodeAt(i)===10) { line=i+1; continue; }
    if (i-line<4096) continue;
    const unit=text.charCodeAt(i);
    if (unit>=0xdc00 && unit<=0xdfff) continue;
    result.push(text.slice(start,i));
    start=line=i;
  }
  result.push(text.slice(start));
  return result;
}
