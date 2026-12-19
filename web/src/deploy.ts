import type {TargetState} from './api.ts';

export const reasons:Record<string,string>={
  catalog_changed:'The deployment targets changed. Check the current destination and history.',
  backup_restored:'The server was restored from a backup. Check delivery history and the receiver.',
  steam_configuration:'Check SteamCMD, account access and the rollback BuildID.',
  steam_pending:'Check the previous Steam operation and its local ledger first.',
  preparation_failed:'Check this profile and the QA assignment before approving again.',
  package_unavailable:'Check the QA package, archive layout and free space.',
  folder_unavailable:'Check folder access and hard link support on the publisher.',
  folder_conflict:'The existing file could not be verified. Inspect it before reconciliation.',
  receipt_unknown:'Check the receiver and read the history before taking action.',
  transport_unknown:'The receiver may have accepted the package. Check the result before reconciling.',
  not_published:'The publisher confirmed no publication. Review this target before retrying.'
};

export function describe(s:TargetState, now:number) {
  switch(s.status){
    case 'pending':
      if(s.phase==='uncertain') return 'Reconciliation required';
      if(s.last_seen===null || Math.abs(now-s.last_seen)>45000) return 'Signal missing · check publisher';
      return s.phase==='sending'?'Transferring package':'Preparing package';
    case 'expired':return 'Approval expired · review again';
    case 'configuration_changed':return 'Profile changed · restore the original settings';
    case 'queued':return 'Waiting for the publisher';
    case 'failed':return 'Stopped · review before retrying';
    case 'restored':
    case 'reconciled':
    case 'uploaded':return 'Verify the clean installation';
    default:return '';
  }
}

export function eligible(s:TargetState,action?:string){
  return ['idle','expired','failed'].includes(s.status) && (action!=='rollback'||s.target.rollback);
}

export function command(project:string,target:string,assignment:string,operation:string,status:string){
  const prefix='smelter --role publisher deploy ';
  const args=[project,target,assignment].join(' ');
  if(['uploaded','restored','reconciled'].includes(status))
    return prefix+'verify '+args+' <install-directory> --operation '+operation;
  return prefix+'history '+project+' --operation '+operation+' --limit 20';
}
