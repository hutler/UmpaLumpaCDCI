// Operator-only. Proof comes from the authenticated adapter snapshot and the
// local administrator's approval. Never forward a browser request as proof.
export const inspectM10 = (host, installation) =>
  host.call({op:'m10-inspect',installation:installation?.installation ?? installation});

// Phase one applies the mode but keeps all access fenced until the PSina
// adapter has acknowledged this sequence. A fresh snapshot is required on
// every startup. A repeated snapshot never repeats a mode change or rotation.
export async function syncM10(host, proof) {
  const {installation, mode, pilot=[], inventory_id, generation, sequence, last_ack,
    owner_confirmed, local_confirmed, capability, recovery_id, recovery_verified, captured_at, report_hash} = proof;
  const fields={installation,mode,pilot:[...pilot].sort(),inventory_id,generation,sequence,last_ack,
    owner_confirmed,local_confirmed,capability,recovery_id,recovery_verified,captured_at};
  let current=await inspectM10(host,installation);
  const same=current.inventory_id===inventory_id;
  if (current.phase==='applied' && same && last_ack===sequence) {
    return host.call({...fields,op:'m10-ready'});
  }
  if (current.phase!=='committed') {
    current=await host.call({...fields,op:'m10-prepare',report_hash:report_hash??current.report_hash});
    if (current.phase==='prepared') {
      await host.call({...fields,op:'m10-commit'});
      current=await inspectM10(host,installation);
    }
  }
  if (last_ack!==sequence) {
    if (current.inventory_id!==inventory_id || current.sequence!==sequence ||
        current.generation!==generation || current.mode!==mode)
      throw new Error('Smelter requires reconciliation');
    return current;
  }
  return host.call({...fields,op:'m10-ack'});
}
