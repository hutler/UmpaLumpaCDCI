// Trusted process only. The caller binds the operator's installation, project
// and local_project from the SAME site used to create the authenticated F14
// human session. Neither the portable profile nor a link supplies that context.
// No generic RPC, credentials, raw reports, local paths or fallback tokens.
import {createHash} from 'node:crypto';

const id = value => typeof value === 'string' && /^[A-Za-z0-9][A-Za-z0-9_-]{0,95}$/.test(value);
const uuid = value => typeof value === 'string' &&
  /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(value) && /[1-9a-f]/.test(value);
const digest = value => typeof value === 'string' && /^[a-f0-9]{64}$/.test(value);
const positive = value => Number.isSafeInteger(value) && value > 0;
const relative = value => typeof value === 'string' && !/[\\:*?"<>|#%\x00-\x1f\x7f-\x9f]/.test(value)
  && value.split('/').every(part => part && !/[. ]$/.test(part));
const statuses = new Set(['queued','running','cancelling','succeeded','failed','cancelled','lost']);

function check(ok,code='invalid_link') {
  if (!ok) throw Object.assign(new Error(code),{code});
}
function shape(obj,required,optional=[]) {
  check(obj && Object.getPrototypeOf(obj)===Object.prototype &&
    required.every(k => Object.hasOwn(obj,k)) &&
    Object.keys(obj).every(k => required.includes(k) || optional.includes(k)));
}

// Input is an already parsed JSON record. Copy before the first await. Only
// values from the private copy are used to bind reads or identify responses.
function snapshot(input) {
  let link;
  try { link=structuredClone(input); } catch { check(false); }
  shape(link,['schema_version','installation_id','project_id','local_project',
    'pipeline_id','run_id','attempt_id'],['artifact','channel','lode']);
  check(link.schema_version===1,'unsupported_version');
  check(id(link.installation_id) && id(link.project_id) && id(link.local_project) &&
    uuid(link.pipeline_id) && uuid(link.run_id) && uuid(link.attempt_id));
  if (Object.hasOwn(link,'artifact')) {
    const a=link.artifact;
    shape(a,['path','size','sha256']);
    check(relative(a.path) && Number.isSafeInteger(a.size) && a.size>=0 && digest(a.sha256));
  }
  if (Object.hasOwn(link,'channel')) {
    const c=link.channel;
    shape(c,['name','assignment_id']);
    check(link.artifact && ['qa','release-candidate'].includes(c.name) && uuid(c.assignment_id));
  }
  if (Object.hasOwn(link,'lode')) {
    const s=link.lode;
    shape(s,['installation_id','depot','depot_id','branch','revision','path'],['shelf','object_id']);
    check(id(s.installation_id) && typeof s.depot==='string' && /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$/.test(s.depot)
      && positive(s.depot_id) && positive(s.revision) && relative(s.path) && relative(s.branch)
      && !s.branch.startsWith('-') && Buffer.byteLength(s.branch)<=128);
    if (Object.hasOwn(s,'object_id')) check(digest(s.object_id));
    if (Object.hasOwn(s,'shelf')) {
      shape(s.shelf,['id','version']);
      check(positive(s.shelf.id) && positive(s.shelf.version));
    }
  }
  return link;
}

export function bindSmelterReader({session,installationId,projectId,localProject}) {
  check(id(installationId) && id(projectId) && id(localProject) &&
    typeof session?.run==='function','unavailable');
  const run=session.run.bind(session);
  async function read(op,params) {
    // Bridge errors can contain private details. Do not copy upstream messages.
    try { return await run(op,params); } catch { check(false,'unavailable'); }
  }
  async function status(link) {
    check(link.installation_id===installationId && link.project_id===projectId &&
      link.local_project===localProject,'unavailable');
    // F14 orders this project's runs newest first. A prepend between reads
    // pushes earlier rows right. Follow the moving tail, but allow only two
    // extra reads beyond the first snapshot's page count, even under churn.
    let remaining,previousTotal=0,offset=0;
    do {
      const page=await read('runs',{offset,limit:100});
      check(Number.isSafeInteger(page?.total) && page.total>=0 && Array.isArray(page.items)
        && page.items.length<=100,'unavailable');
      remaining??=Math.ceil(page.total/100)+2;
      const item=page.items.find(row => row?.run===link.run_id);
      if (item) {
        check(item.pipeline===link.pipeline_id && item.attempt===link.attempt_id
          && statuses.has(item.status),'unavailable');
        return {status:item.status};
      }
      if (page.items.length<100) break;
      // When more than a page arrived, skip the rows already inspected.
      offset+=offset===0 ? 100 : Math.max(100,page.total-previousTotal);
      previousTotal=page.total;
    } while (offset<previousTotal && --remaining>0);
    check(false,'unavailable');
  }

  return Object.freeze({
    async card(input) {
      return status(snapshot(input));
    },
    // The operator supplies a private staging sink. Discard its content on
    // failure. Publish only after this promise resolves and verify the receipt.
    async download(input,write) {
      const link=snapshot(input);
      check(link.channel && typeof write==='function','unsupported_operation');
      await status(link);
      const {artifact:{path,size,sha256},channel:{name:channel,assignment_id:event},
        run_id:run,attempt_id:attempt}=link;
      async function current() {
        const h=await read('head',{channel});
        check(typeof h?.path==='string','unsupported_operation');
        check(h.event===event && h.run===run && h.attempt===attempt &&
          h.size===size && h.path===path && h.sha256===sha256,'stale_reference');
      }
      await current();
      const hash=createHash('sha256');
      let offset=0;
      do {
        const part=await read('package',{channel,event,run,attempt,sha256,offset});
        check(part?.size===size && typeof part.hex==='string' &&
          part.hex.length===Math.min(8192,size-offset)*2 && /^[a-f0-9]*$/.test(part.hex),'integrity_error');
        const bytes=Buffer.from(part.hex,'hex');
        hash.update(bytes);
        offset+=bytes.length;
        if (bytes.length) await write(bytes);
      } while (offset<size);
      check(hash.digest('hex')===sha256,'integrity_error');
      // The writer can yield to other work. Reconfirm both decisions before
      // the owner commits the private staged result, even for one short chunk.
      await status(link);
      await current();
      return {size,sha256};
    }
  });
}
