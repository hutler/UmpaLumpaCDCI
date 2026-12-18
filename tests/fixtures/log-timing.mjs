import assert from 'node:assert/strict';

const ms=ns=>Number(ns)/1e6;
const phases=['socketMs','headersMs','bodyMs'];

// The clocks of the local producers and the HTTP client share a monotonic
// origin. The server contributes durations only. Never subtract wall clocks.
function serverTiming(raw) {
  if (raw===undefined) return {};
  const us=raw.split(',').map(Number);
  assert.ok(us.length===4 && us.every(Number.isSafeInteger),'bad x-smelter-log-us');
  const [lookup,read,age,append]=us;
  const values={lookupMs:lookup/1000,readMs:read/1000};
  if (age>=0 && append>=0) Object.assign(values,{ageMs:age/1000,appendMs:append/1000});
  return values;
}

function requestTiming(poll,prev) {
  const {start,socket,headers,end,due}=poll;
  assert.ok(start<=socket && socket<=headers && headers<=end);
  const row={socketMs:ms(socket-start),headersMs:ms(headers-socket),
    bodyMs:ms(end-headers),requestMs:ms(end-start),...serverTiming(poll.server)};
  if (row.lookupMs!==undefined)
    row.outsideHandlerMs=Math.max(0,ms(headers-start)-row.lookupMs-row.readMs);
  if (prev) {
    row.periodMs=ms(start-prev.start);
    row.timerLateMs=Math.max(0,ms(start-due));
  }
  return row;
}

// A producer may emit while a poll is already in flight, or multiple polls
// may finish before the line appears. Clip each phase to the sample window.
// The three HTTP phases plus pollGapMs add up to the original latency.
function lineTiming({samples,polls},worker,seq) {
  const {stamp,pollIndex}=samples[seq];
  const current=polls[pollIndex];
  const row={worker,seq,totalMs:ms(current.end-stamp),priorMisses:0};
  const totals=[0n,0n,0n];
  for(let i=pollIndex;i>=0 && polls[i].end>stamp;i--) {
    const p=polls[i];
    if (i!==pollIndex && p.start>=stamp) row.priorMisses++;
    const marks=[p.start,p.socket,p.headers,p.end];
    for(let k=0;k<totals.length;k++) {
      if (marks[k+1]>stamp) totals[k]+=marks[k+1]-(marks[k]>stamp?marks[k]:stamp);
    }
  }
  row.pollGapMs=ms(current.end-stamp-totals.reduce((a,b)=>a+b));
  assert.ok(row.pollGapMs>=0);
  phases.forEach((name,i)=>{row[name]=ms(totals[i])});
  const {lookupMs,readMs,ageMs,appendMs,outsideHandlerMs}=current.timing;
  // Nested durations refer to the returning request, not to all prior polls.
  if (lookupMs!==undefined) Object.assign(row,{lookupMs,readMs,outsideHandlerMs});
  // Age and append refer only to the last complete line of the chunk. The
  // upper bound also includes time from response preparation to Node headers.
  if (ageMs!==undefined && !current.partial && samples[seq+1]?.pollIndex!==pollIndex) {
    const beforeAppendUpperMs=Math.max(0,ms(current.headers-stamp)-ageMs-appendMs);
    const beforeAppendLowerMs=Math.max(0,beforeAppendUpperMs-outsideHandlerMs);
    Object.assign(row,{ageMs,appendMs,beforeAppendLowerMs,beforeAppendUpperMs});
  }
  return row;
}

export function logTiming(streams,stats,round) {
  const requests=[],lines=[],early=[],last=[];
  const lookupMode=streams[0].polls[0].mode;
  assert.ok([undefined,'writer','reader','tail'].includes(lookupMode),'bad x-smelter-log-mode');
  let tailHits=0;
  const over250BySeq=Array(streams[0].samples.length).fill(0);
  streams.forEach((stream,worker)=>{
    const {samples,polls}=stream;
    for(const [i,poll] of polls.entries()) {
      assert.equal(poll.mode,lookupMode,'inconsistent x-smelter-log-mode');
      if (poll.source==='tail') tailHits++;
      poll.timing=requestTiming(poll,polls[i-1]);
      requests.push(poll.timing);
    }
    for(const seq of samples.keys()) {
      const row=lineTiming(stream,worker,seq);
      lines.push(row);
      (seq===samples.length-1?last:early).push(row.totalMs);
      if (row.totalMs>250) over250BySeq[seq]++;
    }
  });
  function summarize(rows) {
    const values={};
    for(const row of rows) {
      for(const field in row) {
        if (field.endsWith('Ms')) (values[field]??=[]).push(row[field]);
      }
    }
    return Object.fromEntries(Object.entries(values).map(([field,list])=>[field,stats(list)]));
  }
  const worst=lines.sort((a,b)=>b.totalMs-a.totalMs).slice(0,8).map(row=>
    Object.fromEntries(Object.entries(row).map(([field,n])=>[field,round(n)])));
  return {lookupMode,tailHits,earlyMs:stats(early),lastMs:stats(last),over250BySeq,
    linesWithPriorMisses:lines.filter(line=>line.priorMisses>0).length,
    polls:summarize(requests),lines:summarize(lines),worst};
}
