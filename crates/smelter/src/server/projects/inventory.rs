//! Read-only impact analysis. Never resolve a ref, run a module, or return a raw plan/Hello.
use super::{Error, Extension, FORBIDDEN, INVALID, Json, Role, Shared, State};
use crate::{
    config,
    deployment::{Catalog, External},
    server::store,
};
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use smelter_protocol::{
    Capabilities, Job, Plan,
    extensions::{Identity, Snapshot},
};
use sqlx::Row;
use std::collections::{BTreeMap, BTreeSet};

fn pins<'a>(plan: &'a Plan, job: &'a Job) -> impl Iterator<Item = &'a Identity> {
    plan.agent_extensions(job)
        .chain(job.report.iter().filter_map(|s| s.pin.as_ref()))
}

fn declarations(plan: &Plan, registry: Option<&Snapshot>) -> Vec<Value> {
    let ids: BTreeSet<_> = plan
        .sources
        .iter()
        .filter_map(|s| s.extension.as_ref().map(|id| ("source", id)))
        .chain(plan.jobs.values().flat_map(|j| {
            j.step
                .iter()
                .map(|s| ("step", &s.extension))
                .chain(j.report.iter().map(|s| ("report", &s.extension)))
        }))
        .collect();
    ids.into_iter()
        .map(|(kind, id)| {
            let pin = registry.and_then(|r| r.active(id, kind).ok());
            json!({"kind":kind,"id":id,"pin":pin})
        })
        .collect()
}

fn candidates(agents: &[Capabilities], plan: &Plan, job: &Job) -> Value {
    let mut reason = "no_online_agent";
    let mut count = 0;
    for caps in agents {
        if !store::compatible(caps, plan) || !store::supports(caps, &job.requires) {
            if reason == "no_online_agent" {
                reason = "requirements_or_protocol";
            }
        } else if !store::extension_support(caps, plan, job) {
            reason = "missing_pin_or_wire";
        } else if let Err(why) = store::accelerator_match(caps, plan, job, store::now_ms() as u64) {
            reason = why;
        } else {
            count += 1;
        }
    }
    json!({"compatible":count,"reason":(count==0).then_some(reason)})
}

pub(in crate::server) async fn overview(
    State(app): State<Shared>,
    Extension(role): Extension<Role>,
    Extension(catalog): Extension<Catalog>,
) -> Result<Json<Value>, Error> {
    if role != Role::Admin {
        return Err(FORBIDDEN);
    }
    let local = app.clone();
    let (registry, projects) = tokio::task::spawn_blocking(move || {
        let registry = local
            .store
            .logs
            .parent()
            .and_then(|dir| Snapshot::load(dir).ok());
        let projects = local
            .access
            .projects
            .values()
            .map(|p| {
                let modules = config::preview(&p.file)
                    .ok()
                    .map(|plan| declarations(&plan, registry.as_ref()));
                json!({"project":p.name,"modules":modules})
            })
            .collect::<Vec<_>>();
        (registry, projects)
    })
    .await
    .map_err(|_| INVALID)?;
    let available: BTreeSet<_> = registry
        .as_ref()
        .map(Snapshot::available)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let online = app.online.lock().await.clone();
    let mut tx = app.store.readers.begin().await?;
    let mut agents = vec![];
    let mut eligible = vec![];
    for row in sqlx::query("SELECT a.id,a.capabilities,d.agent_id IS NOT NULL AS draining,
        a.digest LIKE 'revoked:%' AS revoked FROM agents a LEFT JOIN agent_drain d ON d.agent_id=a.id ORDER BY a.id")
        .fetch_all(&mut *tx).await? {
        let id:&str=row.try_get("id")?;
        let connected=online.contains(id);
        let draining:bool=row.try_get("draining")?;
        let revoked:bool=row.try_get("revoked")?;
        let caps:Option<Capabilities>=row.try_get::<Option<&str>,_>("capabilities")?.and_then(|v|serde_json::from_str(v).ok());
        let modules=caps.iter().flat_map(|c|&c.extensions).filter(|p|matches!(p.kind.as_str(),"source"|"step")&&p.validate().is_ok()).collect::<BTreeSet<_>>();
        let reg=caps.as_ref().and_then(|c|c.extension_registry.as_ref());
        agents.push(json!({"id":id,"online":connected,"draining":draining,"revoked":revoked,
            "wire":caps.as_ref().and_then(|c|c.extension_wire),"modules":modules,
            "status":reg.map(|r|r.status),"snapshot":reg.is_some_and(|r|r.source_provider)}));
        if connected && !draining && !revoked && let Some(c)=caps{eligible.push(c)}
    }
    // Count each pin once per pipeline, regardless of parallel jobs or retries.
    // Stream historical plans so memory scales with distinct pins, not run history.
    let mut history = BTreeMap::new();
    let mut rows = sqlx::query(
        r#"SELECT project,pipeline_id,plan FROM pipelines
        WHERE instr(plan,'"extension_wire"')>0 ORDER BY rowid DESC"#,
    )
    .fetch(&mut *tx);
    while let Some(row) = rows.try_next().await? {
        let project: Option<String> = row.try_get("project")?;
        let plan: Plan = serde_json::from_str(row.try_get("plan")?).map_err(|_| INVALID)?;
        let pipeline: &str = row.try_get("pipeline_id")?;
        for pin in plan
            .jobs
            .values()
            .flat_map(|j| pins(&plan, j))
            .collect::<BTreeSet<_>>()
        {
            history
                .entry((project.clone(), pin.clone()))
                .or_insert_with(|| (0u64, pipeline.to_owned()))
                .0 += 1;
        }
    }
    drop(rows);
    let history=history.into_iter().map(|((project,pin),(count,latest))|{
        json!({"project":project,"pin":pin,"count":count,"latest":latest,"available":available.contains(&pin)})
    }).collect::<Vec<_>>();
    let mut jobs = vec![];
    let mut rows=sqlx::query(r#"SELECT r.run_id,r.name,r.status,p.project,p.plan
        FROM runs r JOIN pipelines p USING(pipeline_id)
        WHERE r.status IN ('queued','running','cancelling') AND instr(p.plan,'"extension_wire"')>0 ORDER BY r.rowid"#).fetch(&mut *tx);
    while let Some(row) = rows.try_next().await? {
        let plan: Plan = serde_json::from_str(row.try_get("plan")?).map_err(|_| INVALID)?;
        let name: &str = row.try_get("name")?;
        let job = plan.jobs.get(name).ok_or(INVALID)?;
        let needs = pins(&plan, job).collect::<BTreeSet<_>>();
        if needs.is_empty() {
            continue;
        }
        jobs.push(json!({"run_id":row.try_get::<&str,_>("run_id")?,"project":row.try_get::<Option<&str>,_>("project")?,
            "name":name,"status":row.try_get::<&str,_>("status")?,"pins":needs,"agents":candidates(&eligible,&plan,job),
            "available":needs.iter().all(|p|available.contains(*p))}));
    }
    drop(rows);
    let mut deliveries = vec![];
    for row in sqlx::query("SELECT d.project,d.target,d.operation,d.status,b.extension FROM deployment_log d
        JOIN deployment_bindings b USING(operation) WHERE b.extension IS NOT NULL
        AND d.status IN ('queued','pending','uploaded','reconciled')
        AND d.seq=(SELECT max(seq) FROM deployment_events e WHERE e.operation=d.operation) ORDER BY d.seq DESC")
        .fetch_all(&mut *tx).await?{
        let ext:External=serde_json::from_str(row.try_get("extension")?).map_err(|_|INVALID)?;
        deliveries.push(json!({"project":row.try_get::<&str,_>("project")?,"target":row.try_get::<&str,_>("target")?,
            "status":row.try_get::<&str,_>("status")?,"operation":row.try_get::<&str,_>("operation")?,"pin":ext.identity}));
    }
    tx.commit().await?;
    let targets = catalog
        .targets
        .iter()
        .filter_map(|t| {
            t.extension
                .as_ref()
                .map(|e| json!({"project":t.project,"target":t.id,"pin":e.identity}))
        })
        .collect::<Vec<_>>();
    Ok(Json(
        json!({"server":registry.as_ref().map(Snapshot::list),"projects":projects,"agents":agents,
        "history":history,"jobs":jobs,"publisher":{"inventory":"unknown","targets":targets,"deliveries":deliveries},
        "guidance":"Check extension list on each node. Enable the exact pin locally before retry or reconciliation."}),
    ))
}
