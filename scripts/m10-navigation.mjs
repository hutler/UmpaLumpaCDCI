// Trusted operator profile only. No discovery, redirects from user input or
// network fetches. A routing key identifies a registration, never authorizes it.
import {createHash} from 'node:crypto';
import {isDeepStrictEqual as same} from 'node:util';
import {shnirBuild} from './m10-shnir.mjs';
import {lodePin} from './m10-lode.mjs';

const versions={
  smelter:['1.4.1','1.0','runs.read'],
  shnir:['1.0.0-rc.2','1.0','detail.read'],
  lode:['0.5.4','1.0+psina.740450a4','revision.read']
};
function check(ok,code='binding_mismatch') {
  if(!ok) throw Object.assign(Error(code),{code});
}
const https=s=>typeof s==='string' && s.startsWith('https://') && new URL(s).origin===s;
const exact=(value,keys)=>check(value && same(Object.keys(value).sort(),keys.split(' ').sort()));

export function navigation(config,{installation,issuer,redirectUri,clientId}) {
  const {profile,links}=structuredClone(config);
  exact(profile,'schema_version issuer installations');
  check(profile.schema_version===1,'unsupported_version');
  check(https(issuer) && issuer===profile.issuer);
  const rows=profile.installations;
  check(rows.length===3);
  const entries={};
  for(const product of Object.keys(versions)) {
    const row=rows.find(r=>r.product===product);
    exact(row,'product instance installation_id origin client_id adapter_version product_version contract_version capability_version capabilities projects');
    const [version,adapter,op]=versions[product];
    check(row.product_version===version && row.adapter_version===adapter &&
      row.contract_version===1 && row.capability_version===1,'unsupported_version');
    check(same(row.capabilities,[op]),'unsupported_operation');
    check(https(row.origin) && typeof row.client_id==='string' && row.client_id &&
      /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,95}$/.test(row.installation_id) && row.projects.length===1);
    exact(row.projects[0],product==='lode'?'project_id local_project depot depot_id':'project_id local_project');
    entries[product]={...row,...row.projects[0]};
  }
  for(const key of ['installation_id','client_id']) check(new Set(rows.map(r=>r[key])).size===3);
  check(new Set([...rows.map(r=>r.origin),issuer].map(s=>new URL(s).hostname)).size===4);
  const {smelter,shnir,lode}=entries;
  check(smelter.installation_id===installation && smelter.client_id===clientId &&
    smelter.origin+'/callback'===redirectUri && smelter.project_id===shnir.project_id &&
    smelter.project_id===lode.project_id && lode.depot===lode.local_project);
  const records=new Map();
  for(const {build,source} of links) {
    shnirBuild(build,smelter);
    lodePin(source);
    check(source.installation_id===lode.installation_id && source.depot===lode.depot &&
      source.depot_id===lode.depot_id && !records.has(build.attempt_id));
    const key=createHash('sha256').update(JSON.stringify(Object.entries(source).sort())).digest('hex');
    records.set(build.attempt_id,{build,source,path:'/revision/'+key});
  }
  return {
    peer(site) {
      const row=entries[site.kind];
      check(['shnir','lode'].includes(site.kind) && site.issuer===issuer && row.client_id===site.clientId &&
        row.origin+'/callback'===site.redirectUri && site.installation===row.installation_id &&
        site.project===row.project_id && site.local_project===row.local_project);
    },
    buildURL(card) {
      return smelter.origin+'/#build='+encodeURIComponent(JSON.stringify(shnirBuild(card,smelter)));
    },
    sourceURL(card) {
      const record=records.get(card.attempt_id);
      if(record && same(record.build,card)) return lode.origin+record.path;
    },
    sourcePath(ref) {
      const record=[...records.values()].find(r=>same(r.source,ref));
      check(record);
      return record.path;
    }
  };
}
