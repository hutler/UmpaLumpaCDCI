use super::{Store, now_ms, run};
use anyhow::{Context, Result};
use futures_util::{StreamExt, TryStreamExt, stream};
use smelter_protocol::{
    ACCELERATOR_TTL_MS, ACCELERATOR_WIRE, AcceleratorMode, AcceleratorProfile, ArtifactInput,
    Assignment, Capabilities, ExtensionStatus, Job, Pipeline, Plan, Requirements, Run, Status,
    accelerator_project,
};
use sqlx::{Row, SqliteConnection};
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;
mod queue;
#[cfg(test)]
mod tests;

pub(in crate::server) enum Dispatch {
    Idle,
    Refresh,
    Assign(Box<Run>),
}

fn id() -> String {
    Uuid::new_v4().to_string()
}

pub(in crate::server) fn supports(agent: &Capabilities, r: &Requirements) -> bool {
    unmet(agent, r).next().is_none()
}

fn unmet(agent: &Capabilities, r: &Requirements) -> impl Iterator<Item = &'static str> {
    [
        ("os", r.os.as_ref().is_none_or(|os| os == &agent.os)),
        ("memory", agent.memory_mb >= r.memory_mb),
        ("disk", agent.disk_mb >= r.disk_mb),
        ("gpu", !r.gpu || agent.gpu),
        ("labels", r.labels.iter().all(|l| agent.labels.contains(l))),
        (
            "tools",
            r.tools.iter().all(|(tool, version)| {
                agent
                    .tools
                    .get(tool)
                    .is_some_and(|v| version == "*" || version == v)
            }),
        ),
    ]
    .into_iter()
    .filter_map(|(name, ok)| (!ok).then_some(name))
}

pub(in crate::server) fn compatible(agent: &Capabilities, plan: &Plan) -> bool {
    if agent.isolation != plan.isolated
        || (plan.sources.iter().any(|s| s.provider.is_some())
            && !agent
                .extension_registry
                .as_ref()
                .is_some_and(|r| r.status == ExtensionStatus::Ready && r.source_provider))
    {
        return false;
    }
    // M1 silently ignores newer fields, including isolation and checkout options.
    agent.m2
        || (!plan.isolated
            && plan.engine.is_none()
            && plan.sources.iter().all(|s| {
                !s.lfs
                    && !s.submodules
                    && s.sparse.is_empty()
                    && s.patches.is_empty()
                    && s.include.is_empty()
                    && s.exclude.is_empty()
                    && s.stream.is_none()
                    && s.pr.is_none()
                    && s.shelf.is_none()
            }))
}

fn supports_pin(
    agent: &Capabilities,
    plan: &Plan,
    pin: &smelter_protocol::extensions::Identity,
) -> bool {
    plan.extension_wire == Some(smelter_protocol::EXTENSION_WIRE)
        && agent.extension_wire == plan.extension_wire
        && agent
            .extension_registry
            .as_ref()
            .is_none_or(|r| r.status == ExtensionStatus::Ready)
        && agent.extensions.contains(pin)
}

pub(in crate::server) fn extension_support(agent: &Capabilities, plan: &Plan, job: &Job) -> bool {
    if job.step.as_ref().is_some_and(|s| s.pin.is_none())
        || plan
            .sources
            .iter()
            .any(|s| s.kind == "extension" && s.pin.is_none())
    {
        return false;
    }
    plan.agent_extensions(job)
        .all(|pin| supports_pin(agent, plan, pin))
}

fn score(agent: &Capabilities, plan: &Plan) -> usize {
    plan.sources
        .iter()
        .filter(|s| agent.cache.contains(&s.url))
        .count()
}

// Use the very same decision for assignment, queue diagnostics and inventory.
// Prefer can fall back only on a trusted, current profile for this project.
pub(in crate::server) fn accelerator_match<'a>(
    agent: &'a Capabilities,
    plan: &Plan,
    job: &Job,
    now: u64,
) -> Result<Option<&'a AcceleratorProfile>, &'static str> {
    let Some(spec) = &job.accelerator else {
        return Ok(None);
    };
    if agent.accelerator_wire != Some(ACCELERATOR_WIRE) || agent.extension_registry.is_none() {
        return Err("accelerator_protocol");
    }
    let mut profiles = agent
        .accelerators
        .iter()
        .filter(|p| p.provider == spec.provider && p.profile == spec.profile);
    let profile = profiles.next().ok_or("accelerator_profile")?;
    if profiles.next().is_some() || profile.pin.validate().is_err() {
        return Err("accelerator_profile");
    }
    if !profile
        .projects
        .contains(&accelerator_project(&plan.sources))
    {
        return Err("accelerator_project");
    }
    if now.saturating_sub(profile.measured_at_ms) > ACCELERATOR_TTL_MS
        || profile.measured_at_ms.saturating_sub(now) > 5_000
    {
        return Err("accelerator_stale");
    }
    if !profile.ready && spec.mode == AcceleratorMode::Required {
        return Err("accelerator_unavailable");
    }
    Ok(Some(profile))
}

fn status(runs: &[Run]) -> Status {
    use Status::*;
    for result in [Running, Cancelling, Queued, Failed, Lost, Cancelled] {
        if runs.iter().any(|r| r.status == result) {
            return result;
        }
    }
    Succeeded
}

// One ordered join gives every pipeline and all its attempts from the same
// snapshot. Keep only the current group and one row of lookahead in memory.
fn history(
    reader: &mut SqliteConnection,
    limit: Option<u32>,
    before: Option<String>,
    project: Option<String>,
) -> stream::BoxStream<'_, Result<Pipeline>> {
    // Apply LIMIT to plans, never to joined attempts. Keep the unbounded
    // export on a direct ordered scan without materializing a list of IDs.
    let rows = match limit {
        Some(n) => sqlx::query(
            "SELECT p.pipeline_id AS id,p.plan,p.project,p.created_at AS submitted,r.*
             FROM pipelines p LEFT JOIN runs r ON r.pipeline_id=p.pipeline_id
             WHERE p.rowid IN (
               SELECT rowid FROM pipelines WHERE rowid < CASE WHEN ?1 IS NULL THEN 9223372036854775807
                 ELSE (SELECT rowid FROM pipelines WHERE pipeline_id=?1 AND (?2 IS NULL OR project=?2)) END
               AND (?2 IS NULL OR project=?2) ORDER BY rowid DESC LIMIT ?3)
             ORDER BY p.rowid DESC,r.rowid",
        ).bind(before).bind(project).bind(n),
        None => sqlx::query(
            "SELECT p.pipeline_id AS id,p.plan,p.project,p.created_at AS submitted,r.*
             FROM pipelines p LEFT JOIN runs r ON r.pipeline_id=p.pipeline_id
             WHERE p.rowid < CASE WHEN ?1 IS NULL THEN 9223372036854775807
               ELSE (SELECT rowid FROM pipelines WHERE pipeline_id=?1 AND (?2 IS NULL OR project=?2)) END
             AND (?2 IS NULL OR p.project=?2)
             ORDER BY p.rowid DESC,r.rowid",
        ).bind(before).bind(project),
    }.fetch(reader);
    stream::try_unfold((rows, None), |(mut rows, pending)| async move {
        let mut row = match pending {
            Some(row) => row,
            None => match rows.try_next().await? {
                Some(row) => row,
                None => return Ok(None),
            },
        };
        let pipeline_id: String = row.try_get("id")?;
        let project: Option<String> = row.try_get("project")?;
        let plan = serde_json::from_str(row.try_get("plan")?)?;
        let created_at = row.try_get("submitted")?;
        let mut runs = Vec::new();
        let mut previous = Vec::new();
        let pending = loop {
            match row.try_get::<Option<bool>, _>("current")? {
                Some(true) => runs.push(run(row, project.clone())?),
                Some(false) => previous.push(run(row, project.clone())?),
                None => {} // A pipeline without any runs.
            }
            let Some(next) = rows.try_next().await? else {
                break None;
            };
            if next.try_get::<&str, _>("id")? != pipeline_id {
                break Some(next);
            }
            row = next;
        };
        let status = status(&runs);
        runs.extend(previous);
        let pipeline = Pipeline {
            project,
            pipeline_id,
            plan,
            created_at,
            runs,
            status,
        };
        Ok(Some((pipeline, (rows, pending))))
    })
    .boxed()
}

#[derive(Debug)]
pub(in crate::server) enum MigrationDenied {
    Blocked,
    Confirm,
}

impl MigrationDenied {
    pub(in crate::server) fn message(&self) -> &'static str {
        match self {
            Self::Blocked => {
                "Server owner blocked schema 10 migration. Verify a schema 9 backup before restarting without --block-accelerator-migration."
            }
            Self::Confirm => {
                "This submission upgrades the database to schema 10 even if cancelled. Verify a schema 9 backup before proceeding."
            }
        }
    }
}

impl std::fmt::Display for MigrationDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}
impl std::error::Error for MigrationDenied {}

impl Store {
    pub(in crate::server) async fn submit(&self, plan: Plan) -> Result<Pipeline> {
        let mut tx = self.pool.begin().await?;
        let pipeline = self.submit_tx(&mut tx, plan).await?;
        tx.commit().await?;
        Ok(pipeline)
    }

    pub(in crate::server) async fn submit_tx(
        &self,
        tx: &mut SqliteConnection,
        plan: Plan,
    ) -> Result<Pipeline> {
        self.submit_project(tx, plan, None, true).await
    }

    pub(in crate::server) async fn submit_project(
        &self,
        tx: &mut SqliteConnection,
        mut plan: Plan,
        project: Option<&str>,
        allow_migration: bool,
    ) -> Result<Pipeline> {
        let pipeline_id = id();
        let created_at = now_ms();
        if let Some(engine) = &mut plan.engine {
            // A retry supplies both values. Never fall through to a newer producer.
            let (run_id, sha256) = sqlx::query_as::<_, (String,String)>(
                "SELECT r.run_id,a.sha256 FROM green g JOIN pipelines p USING(pipeline_id)
                 JOIN runs r USING(pipeline_id) JOIN artifacts a ON a.run_id=r.run_id AND a.attempt_id=r.attempt_id
                 WHERE json_extract(p.plan,'$.config_hash')=? AND coalesce(json_extract(p.plan,'$.isolated'),0)=0
                   AND r.current=1 AND r.status='succeeded' AND r.name=? AND a.path=?
                   AND ((?='' AND ?='') OR (r.run_id=? AND a.sha256=?))
                 ORDER BY g.seq DESC LIMIT 1")
                .bind(&engine.pipeline).bind(&engine.job).bind(&engine.path)
                .bind(&engine.run_id).bind(&engine.sha256)
                .bind(&engine.run_id).bind(&engine.sha256)
                .fetch_optional(&mut *tx).await?.context("no matching successful engine build")?;
            engine.run_id = run_id;
            engine.sha256 = sha256;
        }
        if plan.jobs.values().any(|job| job.accelerator.is_some()) {
            for job in plan.jobs.values() {
                smelter_protocol::validate_accelerator_job(&plan, job)?;
            }
            // Pre-M9 Job rejects new fields. Never let an old server open a
            // database it can no longer read, even after this attempt finishes.
            // Check the resolved plan and the schema on the single writer in
            // this transaction. A project may have changed since validation.
            let version = sqlx::query_scalar::<_, i64>("PRAGMA user_version")
                .fetch_one(&mut *tx)
                .await?;
            if matches!(version, 9 | 1009 | 2009) {
                if self.block_accelerator_migration {
                    return Err(MigrationDenied::Blocked.into());
                }
                if !allow_migration {
                    return Err(MigrationDenied::Confirm.into());
                }
                sqlx::query(if version == 2009 {
                    "PRAGMA user_version=2010"
                } else if version == 1009 {
                    "PRAGMA user_version=1010"
                } else {
                    "PRAGMA user_version=10"
                })
                .execute(&mut *tx)
                .await?;
            }
        }
        sqlx::query("INSERT INTO pipelines(pipeline_id,plan,created_at,project) VALUES (?,?,?,?)")
            .bind(&pipeline_id)
            .bind(serde_json::to_string(&plan)?)
            .bind(created_at)
            .bind(project)
            .execute(&mut *tx)
            .await?;
        let ids: BTreeMap<_, _> = plan.jobs.keys().map(|name| (name, id())).collect();
        let mut runs = Vec::new();
        for (name, job) in &plan.jobs {
            let job_id = &ids[name];
            let row = sqlx::query(
                "INSERT INTO runs (run_id,job_id,command,created_at,status,pipeline_id,name,accelerator)
                    VALUES (?,?,?,?,'queued',?,?,?) RETURNING *",
            )
            .bind(id())
            .bind(job_id)
            .bind(serde_json::to_string(&job.command)?)
            .bind(created_at)
            .bind(&pipeline_id)
            .bind(name)
            .bind(job.accelerator.as_ref().map(serde_json::to_string).transpose()?)
            .fetch_one(&mut *tx)
            .await?;
            runs.push(run(row, project.map(str::to_owned))?);
            for dep in &job.needs {
                sqlx::query("INSERT INTO dependencies(job_id,needs) VALUES (?,?)")
                    .bind(job_id)
                    .bind(ids.get(dep).context("unknown dependency")?)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        Ok(Pipeline {
            project: project.map(str::to_owned),
            pipeline_id,
            plan,
            created_at,
            runs,
            status: Status::Queued,
        })
    }

    pub(in crate::server) async fn pipeline(&self, id: &str) -> Result<Option<Pipeline>> {
        let Some((json, created_at, project)) = sqlx::query_as::<_, (String, i64, Option<String>)>(
            "SELECT plan,created_at,project FROM pipelines WHERE pipeline_id=?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        else {
            return Ok(None);
        };
        let mut runs = Vec::new();
        let mut previous = Vec::new();
        for row in sqlx::query("SELECT * FROM runs WHERE pipeline_id=? ORDER BY rowid")
            .bind(id)
            .fetch_all(&self.pool)
            .await?
        {
            if row.try_get::<bool, _>("current")? {
                runs.push(run(row, project.clone())?)
            } else {
                previous.push(run(row, project.clone())?)
            }
        }
        let status = status(&runs);
        // Current attempts come first for consumers searching by job name.
        runs.extend(previous);
        Ok(Some(Pipeline {
            project,
            pipeline_id: id.to_owned(),
            plan: serde_json::from_str(&json)?,
            created_at,
            runs,
            status,
        }))
    }

    pub(in crate::server) async fn export_pipelines(
        &self,
        limit: Option<u32>,
        before: Option<String>,
        project: Option<String>,
    ) -> Result<axum::body::Body> {
        self.export_history(move |reader| history(reader, limit, before, project))
            .await
    }

    #[cfg(test)]
    pub(in crate::server) async fn pipelines(&self) -> Result<Vec<Pipeline>> {
        let mut reader = self.readers.acquire().await?;
        history(&mut reader, None, None, None).try_collect().await
    }

    pub(in crate::server) async fn assignment(&self, id: &str) -> Result<Option<Box<Assignment>>> {
        let Some((pipeline_id,name,json,pinned))=sqlx::query_as::<_,(String,String,String,Option<String>)>(
            "SELECT r.pipeline_id,r.name,p.plan,r.accelerator FROM runs r JOIN pipelines p USING(pipeline_id) WHERE r.run_id=?"
        ).bind(id).fetch_optional(&self.pool).await? else {return Ok(None)};
        let mut plan: Plan = serde_json::from_str(&json)?;
        let job = plan.jobs.remove(&name).context("invalid stored snapshot")?;
        let accelerator = pinned
            .as_deref()
            .map(serde_json::from_str::<smelter_protocol::AcceleratorSpec>)
            .transpose()?;
        anyhow::ensure!(
            match (&job.accelerator, &accelerator) {
                (None, None) => true,
                (Some(request), Some(bound)) =>
                    bound.pin.is_some()
                        && bound.provider == request.provider
                        && bound.profile == request.profile
                        && bound.mode == request.mode,
                _ => false,
            },
            "missing or inconsistent accelerator assignment"
        );
        let mut inputs = Vec::new();
        if let Some(engine) = plan.engine.filter(|_| job.step.is_none()) {
            inputs.push(ArtifactInput {
                run_id: engine.run_id,
                path: engine.path,
                sha256: engine.sha256,
                attempt_id: String::new(),
            });
        }
        for input in job.inputs {
            let (run_id, attempt_id, sha256) = if job.step.is_some() {
                sqlx::query_as::<_, (String, String, String)>(
                    "SELECT r.run_id,r.attempt_id,COALESCE(a.sha256,'') FROM runs r
                     LEFT JOIN artifacts a ON a.run_id=r.run_id AND a.attempt_id=r.attempt_id AND a.path=?
                     WHERE r.pipeline_id=? AND r.name=? AND r.current=1 AND r.status='succeeded'"
                ).bind(&input.path).bind(&pipeline_id).bind(input.from).fetch_one(&self.pool).await?
            } else {
                let run_id=sqlx::query_scalar("SELECT run_id FROM runs WHERE pipeline_id=? AND name=? AND current=1 AND status='succeeded'")
                    .bind(&pipeline_id).bind(input.from).fetch_one(&self.pool).await?;
                (run_id, String::new(), String::new())
            };
            inputs.push(ArtifactInput {
                run_id,
                attempt_id,
                path: input.path,
                sha256,
            });
        }
        Ok(Some(Box::new(Assignment {
            accelerator,
            isolated: plan.isolated,
            extension_wire: plan.extension_wire,
            step: job.step,
            name,
            pipeline_id,
            sources: plan.sources,
            timeout_secs: job.timeout_secs,
            artifacts: job.artifacts,
            inputs,
        })))
    }

    pub(in crate::server) async fn report(
        &self,
        agent: &str,
        info: Option<&Capabilities>,
    ) -> Result<()> {
        sqlx::query("UPDATE agents SET capabilities=? WHERE id=?")
            .bind(info.map(serde_json::to_string).transpose()?)
            .bind(agent)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    #[cfg(test)]
    pub(in crate::server) async fn assign(&self, agent: &str) -> Result<Option<Run>> {
        match self.dispatch(agent, true).await? {
            Dispatch::Assign(run) => Ok(Some(*run)),
            Dispatch::Idle => Ok(None),
            Dispatch::Refresh => unreachable!(),
        }
    }

    pub(in crate::server) async fn dispatch(&self, agent: &str, fresh: bool) -> Result<Dispatch> {
        self.dispatch_for(agent, fresh, None).await
    }
    pub(in crate::server) async fn dispatch_for(
        &self,
        agent: &str,
        fresh: bool,
        worker: Option<&crate::server::managed_worker::Binding>,
    ) -> Result<Dispatch> {
        // One SQLite connection serializes selection and assignment. Each agent has one slot.
        let mut tx = self.pool.begin().await?;
        let choices = sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
            "SELECT r.run_id,r.pipeline_id,r.name FROM runs r WHERE r.status='queued'
             AND NOT EXISTS (SELECT 1 FROM dependencies d JOIN runs parent ON parent.job_id=d.needs
                WHERE d.job_id=r.job_id AND parent.current=1 AND parent.status!='succeeded')
             ORDER BY r.rowid",
        )
        .fetch_all(&mut *tx)
        .await?;
        if choices.is_empty() {
            tx.commit().await?;
            return Ok(Dispatch::Idle);
        }
        let slots=sqlx::query_as::<_,(String,Option<String>)>(
            "SELECT id,capabilities FROM agents WHERE (id=? OR capabilities IS NOT NULL)
             AND NOT EXISTS (SELECT 1 FROM agent_drain WHERE agent_id=agents.id)
             AND NOT EXISTS (SELECT 1 FROM runs WHERE agent_id=agents.id AND status IN ('running','cancelling'))")
            .bind(agent).fetch_all(&mut *tx).await?;
        if !slots.iter().any(|(id, _)| id == agent) {
            return Ok(Dispatch::Idle);
        }
        let available: HashMap<&str, Capabilities> = slots
            .iter()
            .filter_map(|(id, s)| s.as_ref().map(|s| (id.as_str(), s)))
            .map(|(id, json)| Ok((id, serde_json::from_str(json)?)))
            .collect::<Result<_>>()?;
        let mut plans = HashMap::<String, Plan>::new();
        let now = now_ms() as u64;
        for (key, pipeline, name) in choices {
            let mut accelerator = None;
            if let (Some(pipeline), Some(name)) = (pipeline, name) {
                if let Some(worker) = worker
                    && (worker.reserved(&key) || !worker.accepts(&mut tx, &pipeline).await?)
                {
                    continue;
                }
                // Older M0 agents do not send Hello and must never receive a checkout.
                let Some(me) = available.get(agent) else {
                    continue;
                };
                let plan = match plans.entry(pipeline.clone()) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        let json = sqlx::query_scalar::<_, String>(
                            "SELECT plan FROM pipelines WHERE pipeline_id=?",
                        )
                        .bind(e.key())
                        .fetch_one(&mut *tx)
                        .await?;
                        e.insert(serde_json::from_str(&json)?)
                    }
                };
                let job = &plan.jobs[&name];
                let rank = |agent: &Capabilities| {
                    if !compatible(agent, plan)
                        || !extension_support(agent, plan, job)
                        || !supports(agent, &job.requires)
                    {
                        return None;
                    }
                    let profile = accelerator_match(agent, plan, job, now).ok()?;
                    Some((profile.is_some_and(|p| p.ready), score(agent, plan)))
                };
                let Some(mine) = rank(me) else {
                    continue;
                };
                if worker.is_none()
                    && available
                        .values()
                        .any(|other| rank(other).is_some_and(|r| r > mine))
                {
                    continue;
                }
                if worker.is_some_and(|w| w.pending(&key)) {
                    return Ok(Dispatch::Idle);
                }
                // Refresh outside the transaction. Re-run the entire selection
                // after the agent confirms its current pins under a read lock.
                if !fresh
                    && me.extension_registry.is_some()
                    && (job.accelerator.is_some()
                        || job.requires.disk_mb > 0
                        || plan.agent_extensions(job).next().is_some())
                {
                    tx.commit().await?;
                    return Ok(Dispatch::Refresh);
                }
                if let Some(worker) = worker {
                    if plan.isolated != worker.isolated()
                        || job.publish
                        || job.accelerator.is_some()
                        || plan.engine.is_some()
                    {
                        continue;
                    }
                    if !worker.offer(&pipeline, &key)? {
                        return Ok(Dispatch::Idle);
                    }
                }
                if let Some(mut spec) = job.accelerator.clone() {
                    let profile = accelerator_match(me, plan, job, now)
                        .ok()
                        .flatten()
                        .context("missing accelerator profile")?;
                    spec.pin = Some(profile.pin.clone());
                    accelerator = Some(serde_json::to_string(&spec)?);
                }
            } else if worker.is_some() || available.get(agent).is_some_and(|c| c.isolation) {
                continue;
            }
            let assigned = sqlx::query(
                "UPDATE runs SET status='running',attempt_id=?,agent_id=?,accelerator=?,capabilities=?
                WHERE run_id=? AND status='queued' RETURNING *",
            )
            .bind(id())
            .bind(agent)
            .bind(accelerator)
            .bind(
                available
                    .get(agent)
                    .map(super::history_environment)
                    .map(|c| serde_json::to_string(&c))
                    .transpose()?,
            )
            .bind(key)
            .fetch_one(&mut *tx)
            .await?;
            if let Some(b) = worker {
                b.record(&mut tx, assigned.get("run_id"), assigned.get("attempt_id"))
                    .await?;
            }
            tx.commit().await?;
            // Project names are for history and the queue, not worker dispatch.
            return Ok(Dispatch::Assign(Box::new(run(assigned, None)?)));
        }
        tx.commit().await?;
        Ok(Dispatch::Idle)
    }

    pub(in crate::server) async fn timeout(&self, attempt: &str) -> Result<()> {
        sqlx::query("UPDATE runs SET status='cancelling',reason='timeout' WHERE attempt_id=? AND status='running'")
            .bind(attempt).execute(&self.pool).await?;
        Ok(())
    }
}

pub(super) async fn propagate(tx: &mut SqliteConnection) -> Result<()> {
    sqlx::query("WITH RECURSIVE blocked(job_id) AS (
        SELECT job_id FROM runs WHERE pipeline_id IS NOT NULL AND current=1 AND status IN ('lost','failed','cancelled')
        UNION SELECT d.job_id FROM dependencies d JOIN blocked b ON d.needs=b.job_id
    ) UPDATE runs SET status='cancelled',reason='dependency did not succeed'
      WHERE status='queued' AND job_id IN (SELECT job_id FROM blocked)")
        .execute(tx).await?;
    Ok(())
}

pub(super) async fn lost(tx: &mut SqliteConnection, attempt: &str, reason: &str) -> Result<()> {
    let Some((job_id, name, json, state, count)) = sqlx::query_as::<
        _,
        (String, Option<String>, Option<String>, String, i64),
    >(
        "SELECT r.job_id,r.name,p.plan,r.status,(SELECT count(*) FROM runs WHERE job_id=r.job_id)
         FROM runs r LEFT JOIN pipelines p USING(pipeline_id)
         WHERE r.attempt_id=? AND r.status IN ('running','cancelling')",
    )
    .bind(attempt)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(());
    };
    let mut retry = false;
    let mut message = reason;
    if let (Some(name), Some(json)) = (name, json) {
        let plan: Plan = serde_json::from_str(&json)?;
        let job = &plan.jobs[&name];
        // A managed assignment cannot be retried under another attempt's grants.
        let managed = sqlx::query_scalar::<_, i64>("PRAGMA user_version")
            .fetch_one(&mut *tx)
            .await?
            >= 1000;
        retry = !managed
            && job.safe_retry
            && job.accelerator.is_none()
            && !job.publish
            && job.step.is_none()
            && state == "running"
            && count == 1;
        if job.accelerator.is_some() {
            message =
                "accelerated build outcome unknown; verify processes and remote leases before retry"
        } else if job.publish {
            message = "publication status unknown; verify before retry"
        } else if job.step.is_some() {
            message = "extension step outcome unknown; verify before retry"
        }
    }
    sqlx::query(
        "UPDATE runs SET status='lost',reason=CASE WHEN accelerator IS NOT NULL AND reason IS NOT NULL THEN reason || '; ' || ? ELSE COALESCE(reason,?) END,current=? WHERE attempt_id=?",
    )
    .bind(message)
    .bind(message)
    .bind(!retry)
    .bind(attempt)
    .execute(&mut *tx)
    .await?;
    if retry {
        sqlx::query(
            "INSERT INTO runs(run_id,job_id,pipeline_id,name,command,status,created_at)
            SELECT ?,?,pipeline_id,name,command,'queued',? FROM runs WHERE attempt_id=?",
        )
        .bind(id())
        .bind(job_id)
        .bind(now_ms())
        .bind(attempt)
        .execute(&mut *tx)
        .await?;
    }
    propagate(tx).await
}
