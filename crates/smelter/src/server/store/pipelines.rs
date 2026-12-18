use super::{Store, now_ms, run};
use anyhow::{Context, Result};
use smelter_protocol::{
    ArtifactInput, Assignment, Capabilities, Pipeline, Plan, Requirements, Run, Status,
};
use sqlx::{Row, SqliteConnection};
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;
#[cfg(test)]
mod tests;

fn id() -> String {
    Uuid::new_v4().to_string()
}

fn supports(agent: &Capabilities, r: &Requirements) -> bool {
    r.os.as_ref().is_none_or(|os| os == &agent.os)
        && agent.memory_mb >= r.memory_mb
        && agent.disk_mb >= r.disk_mb
        && (!r.gpu || agent.gpu)
        && r.labels.iter().all(|l| agent.labels.contains(l))
        && r.tools.iter().all(|(tool, version)| {
            agent
                .tools
                .get(tool)
                .is_some_and(|v| version == "*" || version == v)
        })
}

fn compatible(agent: &Capabilities, plan: &Plan) -> bool {
    if agent.isolation != plan.isolated {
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

fn score(agent: &Capabilities, plan: &Plan) -> usize {
    plan.sources
        .iter()
        .filter(|s| agent.cache.contains(&s.url))
        .count()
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

impl Store {
    pub(in crate::server) async fn submit(&self, plan: Plan) -> Result<Pipeline> {
        let mut tx = self.pool.begin().await?;
        let pipeline = Self::submit_tx(&mut tx, plan).await?;
        tx.commit().await?;
        Ok(pipeline)
    }

    pub(in crate::server) async fn submit_tx(
        tx: &mut SqliteConnection,
        plan: Plan,
    ) -> Result<Pipeline> {
        Self::submit_project(tx, plan, None).await
    }

    pub(in crate::server) async fn submit_project(
        tx: &mut SqliteConnection,
        mut plan: Plan,
        project: Option<&str>,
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
                "INSERT INTO runs (run_id,job_id,command,created_at,status,pipeline_id,name)
                    VALUES (?,?,?,?,'queued',?,?) RETURNING *",
            )
            .bind(id())
            .bind(job_id)
            .bind(serde_json::to_string(&job.command)?)
            .bind(created_at)
            .bind(&pipeline_id)
            .bind(name)
            .fetch_one(&mut *tx)
            .await?;
            runs.push(run(row)?);
            for dep in &job.needs {
                sqlx::query("INSERT INTO dependencies(job_id,needs) VALUES (?,?)")
                    .bind(job_id)
                    .bind(ids.get(dep).context("unknown dependency")?)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        Ok(Pipeline {
            pipeline_id,
            plan,
            created_at,
            runs,
            status: Status::Queued,
        })
    }

    pub(in crate::server) async fn pipeline(&self, id: &str) -> Result<Option<Pipeline>> {
        let Some((json, created_at)) = sqlx::query_as::<_, (String, i64)>(
            "SELECT plan,created_at FROM pipelines WHERE pipeline_id=?",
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
                runs.push(run(row)?)
            } else {
                previous.push(run(row)?)
            }
        }
        let status = status(&runs);
        // Current attempts come first for consumers searching by job name.
        runs.extend(previous);
        Ok(Some(Pipeline {
            pipeline_id: id.to_owned(),
            plan: serde_json::from_str(&json)?,
            created_at,
            runs,
            status,
        }))
    }

    pub(in crate::server) async fn pipelines(&self) -> Result<Vec<Pipeline>> {
        let mut histories = Vec::new();
        for id in
            sqlx::query_scalar::<_, String>("SELECT pipeline_id FROM pipelines ORDER BY rowid DESC")
                .fetch_all(&self.pool)
                .await?
        {
            if let Some(pipeline) = self.pipeline(&id).await? {
                histories.push(pipeline);
            }
        }
        Ok(histories)
    }

    pub(in crate::server) async fn assignment(&self, id: &str) -> Result<Option<Box<Assignment>>> {
        let Some((pipeline_id,name,json))=sqlx::query_as::<_,(String,String,String)>(
            "SELECT r.pipeline_id,r.name,p.plan FROM runs r JOIN pipelines p USING(pipeline_id) WHERE r.run_id=?"
        ).bind(id).fetch_optional(&self.pool).await? else {return Ok(None)};
        let mut plan: Plan = serde_json::from_str(&json)?;
        let job = plan.jobs.remove(&name).context("invalid stored snapshot")?;
        let mut inputs = Vec::new();
        if let Some(engine) = plan.engine {
            inputs.push(ArtifactInput {
                run_id: engine.run_id,
                path: engine.path,
                sha256: engine.sha256,
            });
        }
        for input in job.inputs {
            let run_id=sqlx::query_scalar("SELECT run_id FROM runs WHERE pipeline_id=? AND name=? AND current=1 AND status='succeeded'")
                .bind(&pipeline_id).bind(input.from).fetch_one(&self.pool).await?;
            inputs.push(ArtifactInput {
                run_id,
                path: input.path,
                sha256: String::new(),
            });
        }
        Ok(Some(Box::new(Assignment {
            isolated: plan.isolated,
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

    pub(in crate::server) async fn assign(&self, agent: &str) -> Result<Option<Run>> {
        // One SQLite connection serializes selection and assignment. Each agent has one slot.
        let mut tx = self.pool.begin().await?;
        let slots=sqlx::query_as::<_,(String,Option<String>)>(
            "SELECT id,capabilities FROM agents WHERE (id=? OR capabilities IS NOT NULL)
             AND NOT EXISTS (SELECT 1 FROM runs WHERE agent_id=agents.id AND status IN ('running','cancelling'))")
            .bind(agent).fetch_all(&mut *tx).await?;
        let Some((_, capabilities)) = slots.iter().find(|(id, _)| id == agent) else {
            return Ok(None);
        };
        let available: HashMap<&str, Capabilities> = slots
            .iter()
            .filter_map(|(id, s)| s.as_ref().map(|s| (id.as_str(), s)))
            .map(|(id, json)| Ok((id, serde_json::from_str(json)?)))
            .collect::<Result<_>>()?;
        let choices = sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
            "SELECT r.run_id,r.pipeline_id,r.name FROM runs r WHERE r.status='queued'
             AND NOT EXISTS (SELECT 1 FROM dependencies d JOIN runs parent ON parent.job_id=d.needs
                WHERE d.job_id=r.job_id AND parent.current=1 AND parent.status!='succeeded')
             ORDER BY r.rowid",
        )
        .fetch_all(&mut *tx)
        .await?;
        let mut plans = HashMap::<String, Plan>::new();
        for (key, pipeline, name) in choices {
            if let (Some(pipeline), Some(name)) = (pipeline, name) {
                // Older M0 agents do not send Hello and must never receive a checkout.
                let Some(me) = available.get(agent) else {
                    continue;
                };
                let plan = match plans.entry(pipeline) {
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
                let requirements = &plan.jobs[&name].requires;
                if !compatible(me, plan) || !supports(me, requirements) {
                    continue;
                }
                let mine = score(me, plan);
                if available.values().any(|other| {
                    compatible(other, plan)
                        && supports(other, requirements)
                        && score(other, plan) > mine
                }) {
                    continue;
                }
            } else if available.get(agent).is_some_and(|c| c.isolation) {
                continue;
            }
            let assigned = sqlx::query(
                "UPDATE runs SET status='running',attempt_id=?,agent_id=?,capabilities=?
                WHERE run_id=? AND status='queued' RETURNING *",
            )
            .bind(id())
            .bind(agent)
            .bind(capabilities)
            .bind(key)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(Some(run(assigned)?));
        }
        tx.commit().await?;
        Ok(None)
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
        retry = job.safe_retry && !job.publish && state == "running" && count == 1;
        if job.publish {
            message = "publication status unknown; verify before retry"
        }
    }
    sqlx::query(
        "UPDATE runs SET status='lost',reason=COALESCE(reason,?),current=? WHERE attempt_id=?",
    )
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
