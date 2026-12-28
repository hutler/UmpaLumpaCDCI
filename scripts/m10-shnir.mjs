// Trusted Shnir host only. The enrollment and the issue/build association are
// operator records, never parameters supplied by a browser or an event URL.
function requireThat(ok,code='denied') {
  if(!ok) throw Object.assign(Error(code),{code});
}
const id=value=>typeof value==='string' && /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,95}$/.test(value);
const uuid=value=>typeof value==='string' &&
  /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(value) && /[1-9a-f]/.test(value);

// Only the seven build-card coordinates may cross the product boundary.
// In particular, never accept a bearer token, deep link or browser-supplied host.
export function shnirBuild(input,{installation_id,project_id,local_project}) {
  const b=structuredClone(input);
  requireThat(b?.schema_version===1,'unsupported_version');
  requireThat(Object.getPrototypeOf(b)===Object.prototype && Object.keys(b).length===7 &&
    [installation_id,project_id,local_project].every(id) &&
    b.installation_id===installation_id && b.project_id===project_id && b.local_project===local_project &&
    [b.pipeline_id,b.run_id,b.attempt_id].every(uuid),'binding_mismatch');
  return b;
}

export async function bindShnirReader({site,adapter,login,source,target,record}) {
  const {installation_id,project_id,local_project,client_id,issuer,product_version}=source;
  requireThat(product_version==='1.0.0-rc.2' && source.adapter_version==='1.0' &&
    source.contract_version===1 && source.capability_version===1,'unsupported_version');
  requireThat(adapter?.details===true && Array.isArray(source.capabilities) &&
    source.capabilities.includes('detail.read'),'unsupported_operation');
  const {issue_id,revision}=record;
  requireThat(typeof issue_id==='string' && /^[a-f0-9]{32}$/.test(issue_id) &&
    Number.isSafeInteger(revision) && revision>0 && target.project_id===project_id &&
    target.installation_id!==installation_id && [installation_id,project_id,local_project].every(id),
    'binding_mismatch');
  const build=shnirBuild(record.build,target);
  let active=true;
  const current=()=>requireThat(active && site.kind==='shnir' && site.installation===installation_id &&
    site.project===project_id && site.local_project===local_project && site.clientId===client_id &&
    site.issuer===issuer && site.client.state().mode==='managed');
  current();
  // Shnir validates the OIDC audience, subject, PSina assignment and local
  // identity. Its detail action repeats the online and local checks on return.
  const session=await adapter.signIn(site,login);
  requireThat(session.canDetail && session.source==='psina');
  async function read() {
    current();
    const card=await session.run('detail',{issue:issue_id});
    current();
    requireThat(card.installation_id===installation_id && card.project_id===project_id &&
      card.local_project===local_project && card.issue_id===issue_id && card.revision===revision,
      'stale_reference');
    return {issue_id,revision,build:{...build}};
  }
  // Shnir's stdio bridge keeps no browser cookie and offers no logout call.
  // Invalidate this handle, including reads still waiting for the bridge.
  read.close=()=>{active=false;};
  return read;
}
