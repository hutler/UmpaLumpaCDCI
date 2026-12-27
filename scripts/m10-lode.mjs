// Trusted Lode host. Only the operator's registration supplies the reference
// and PSina object key. Browser inputs cannot select a depot or a file.
import {isDeepStrictEqual as same} from 'node:util';

const fields=['installation_id','depot','depot_id','branch','path','revision','object_id'];
const positive=n=>Number.isSafeInteger(n) && n>0;
const relative=s=>typeof s==='string' && !/[\\:*?"<>|#%\x00-\x1f\x7f-\x9f]/.test(s)
  && s.split('/').every(part=>part && !/[. ]$/.test(part));
function requireValid(value,code='unavailable') {
  if(!value) throw Object.assign(new Error(code),{code});
}
export function lodePin(ref) {
  requireValid(ref && Object.getPrototypeOf(ref)===Object.prototype &&
    Object.keys(ref).length===fields.length && fields.every(k=>Object.hasOwn(ref,k)) &&
    typeof ref.installation_id==='string' && /^[A-Za-z0-9][A-Za-z0-9_-]{0,95}$/.test(ref.installation_id) &&
    typeof ref.depot==='string' && /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/.test(ref.depot) &&
    positive(ref.depot_id) && positive(ref.revision) && relative(ref.path) && relative(ref.branch) &&
    !ref.branch.startsWith('-') && Buffer.byteLength(ref.branch)<=128 &&
    typeof ref.object_id==='string' && /^[a-f0-9]{64}$/.test(ref.object_id),'invalid_link');
  return Object.freeze({...ref});
}

// T249 returns all seven coordinates. Never complete an older response using
// fields from the request. The prefix is bytes, not trusted HTML or a URL.
export function lodePreview(ref,observed) {
  const expected=lodePin(ref);
  requireValid(observed && fields.every(k=>Object.hasOwn(observed,k)),'unsupported_operation');
  requireValid(fields.every(k=>observed[k]===expected[k]),'stale_reference');
  const {size,prefix_base64}=observed;
  requireValid(Number.isSafeInteger(size) && size>=0 && typeof prefix_base64==='string' &&
    prefix_base64.length===4*Math.ceil(Math.min(size,65536)/3));
  const bytes=Buffer.from(prefix_base64,'base64');
  requireValid(bytes.length===Math.min(size,65536) && bytes.toString('base64')===prefix_base64);
  return {...expected,size,prefix_base64};
}

// login is the verified result of this installation's rp.finish(). The
// adapter validates the access token online, then loded checks local ACLs.
export async function bindLodeReader({site,adapter,scope,login,source,ref,revisionId}) {
  const registered=lodePin(ref);
  const {issuer,client_id,installation_id,project_id,local_project,depot_id}=source;
  requireValid(source.product_version==='0.5.4' && source.adapter_version==='1.0+psina.740450a4' &&
    source.contract_version===1 && source.capability_version===1,'unsupported_version');
  requireValid(Array.isArray(source.capabilities) && source.capabilities.includes('revision.read') &&
    source.capabilities.every(c=>c==='revision.read'||c==='shelf.propose'),'unsupported_operation');
  requireValid(installation_id===registered.installation_id && local_project===registered.depot &&
    depot_id===registered.depot_id && source.depot===registered.depot && source.branch===registered.branch,
    'binding_mismatch');
  const target={object_type:'revision',object_id:revisionId,operation:'revision.read'};
  const subject=login?.claims?.sub;
  requireValid((login?.kind===undefined || login.kind==='human') && subject &&
    login.claims.iss===issuer && login.claims.azp===client_id);
  let token,tokenId,active=true;
  function current() {
    requireValid(active && site.kind==='lode' && site.installation===installation_id &&
      site.project===project_id && site.local_project===local_project && site.issuer===issuer &&
      site.clientId===client_id && site.subject===subject && same(site.loginTarget,target) &&
      site.client.state().mode==='managed');
  }
  current();
  const work=scope({adapter,installation:site.installation,project:site.project,send:site.send,
    objects:new Map([[revisionId,registered]]),executors:new Map()});
  try {
    ({token}=await adapter.signIn(site,login));
    tokenId=(await adapter.whoami(token)).token_id;
  } catch {requireValid(false);}
  async function read(selection) {
    current();
    requireValid(same(selection,registered));
    let response;
    try {
      response=await work.read(token,revisionId,registered);
      // Discard a delayed result if the PSina grant changed in flight.
      requireValid((await adapter.whoami(token)).token_id===tokenId);
    } catch {requireValid(false);}
    current();
    return lodePreview(registered,response);
  }
  read.close=async()=>{
    if(!active) return;
    active=false;
    // A denied online check may already have removed the adapter session.
    await adapter.logout(token,tokenId).catch(()=>{});
  };
  return read;
}
