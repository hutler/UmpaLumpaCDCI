//! Operations reserved for the trusted adapter. The browser never supplies
//! origin records or membership proofs. No access token is stored in SQLite.
use super::{Shared, field, fresh, m10_ready, uuid};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, SqlitePool};

async fn tables(pool: &SqlitePool) -> Result<()> {
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS m10_members(
        installation TEXT NOT NULL, local_id TEXT NOT NULL, subject TEXT NOT NULL,
        project_id TEXT NOT NULL, project TEXT NOT NULL,
        PRIMARY KEY(installation,local_id,project_id), UNIQUE(installation,local_id,project));
        CREATE TABLE IF NOT EXISTS m10_origins(pipeline_id TEXT PRIMARY KEY REFERENCES pipelines(pipeline_id),origin TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS m10_reports(request_id TEXT PRIMARY KEY,decision_id TEXT NOT NULL UNIQUE,
          receipt_id TEXT NOT NULL UNIQUE,outcome TEXT NOT NULL,ack INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE IF NOT EXISTS m10_delivery(request_id TEXT PRIMARY KEY,decision_id TEXT NOT NULL UNIQUE,
          recipient TEXT NOT NULL, binding TEXT NOT NULL, phase TEXT NOT NULL, external_id TEXT);
        CREATE UNIQUE INDEX IF NOT EXISTS m10_recipient_busy ON m10_delivery(recipient)
          WHERE phase IN ('preparing','sending','uncertain');").execute(pool).await?;
    Ok(())
}

pub(super) async fn membership(
    pool: &SqlitePool,
    q: &Value,
    inst: &str,
    project: &str,
    id: &str,
    actor: &str,
) -> Result<()> {
    m10_ready(pool, inst).await?;
    sqlx::query("SELECT 1 FROM m10_members JOIN psina_links USING(installation,local_id,subject)
        WHERE installation=? AND local_id=? AND subject=? AND m10_members.project=? AND project_id=?")
        .bind(inst).bind(id).bind(actor).bind(project).bind(field(q,"membership")?).fetch_one(pool).await?;
    Ok(())
}

pub(super) async fn origin(
    pool: &SqlitePool,
    q: &Value,
    inst: &str,
    project: &str,
    actor: &str,
) -> Result<Option<Value>> {
    let Some(o) = q.get("origin") else {
        return Ok(None);
    };
    m10_ready(pool, inst).await?;
    tables(pool).await?;
    let mut entry = json!({"installation":inst,"project_id":field(o,"project_id")?,
        "local_project":project,"actor":actor,"request_id":uuid(q,"request_id")?,"op":field(q,"op")?});
    match field(q, "kind")? {
        "human" => {
            ensure!(q["membership"] == o["project_id"], "membership");
            entry["session"] = json!(uuid(o, "session")?);
            entry["assignment_id"] = json!(field(o, "assignment_id")?);
            entry["assignment_version"] = json!(
                o["assignment_version"]
                    .as_u64()
                    .filter(|v| *v > 0)
                    .context("assignment version")?
            );
        }
        "service" => {
            ensure!(q["op"] == "start", "service");
            entry["executor_id"] = json!(field(q, "actor")?);
            entry["decision_id"] = json!(uuid(q, "decision_id")?);
            entry["grant_id"] = json!(uuid(o, "grant_id")?);
            entry["generation"] = json!(o["generation"].as_u64().context("grant generation")?);
        }
        _ => anyhow::bail!("origin"),
    }
    Ok(Some(entry))
}

pub(super) async fn record(
    db: &mut SqliteConnection,
    pipeline: &str,
    origin: &Value,
) -> Result<()> {
    sqlx::query("INSERT INTO m10_origins VALUES (?,?)")
        .bind(pipeline)
        .bind(origin.to_string())
        .execute(&mut *db)
        .await?;
    if let Some(decision) = origin["decision_id"].as_str() {
        sqlx::query("INSERT INTO m10_reports(request_id,decision_id,receipt_id,outcome) VALUES(?,?,?,'completed')")
            .bind(field(origin,"request_id")?).bind(decision).bind(pipeline).execute(&mut *db).await?;
    }
    Ok(())
}

pub(super) async fn handle(app: &Shared, q: &Value, op: &str, inst: &str) -> Result<Value> {
    let pool = &app.store.pool;
    m10_ready(pool, inst).await?;
    tables(pool).await?;
    match op {
        "m10-membership" => {
            let project = field(q, "project")?;
            ensure!(
                smelter_protocol::integration_profile::project_name(project)
                    && app.access.registered(project),
                "project"
            );
            let id = field(q, "local_id")?;
            let subject = field(q, "subject")?;
            let pid = field(q, "project_id")?;
            let mut tx = pool.begin().await?;
            sqlx::query(
                "SELECT 1 FROM psina_links WHERE installation=? AND local_id=? AND subject=?",
            )
            .bind(inst)
            .bind(id)
            .bind(subject)
            .fetch_one(&mut *tx)
            .await?;
            sqlx::query("INSERT OR IGNORE INTO m10_members VALUES(?,?,?,?,?)")
                .bind(inst)
                .bind(id)
                .bind(subject)
                .bind(pid)
                .bind(project)
                .execute(&mut *tx)
                .await?;
            sqlx::query("SELECT 1 FROM m10_members WHERE installation=? AND local_id=? AND subject=? AND project_id=? AND project=?")
                .bind(inst).bind(id).bind(subject).bind(pid).bind(project).fetch_one(&mut *tx).await?;
            tx.commit().await?;
            Ok(json!({"ok":true}))
        }
        "m10-origin" => {
            let s:String=sqlx::query_scalar("SELECT origin FROM m10_origins JOIN psina_jobs USING(pipeline_id)
                WHERE pipeline_id=? AND json_extract(origin,'$.request_id')=request_id AND json_extract(origin,'$.actor')=actor")
                .bind(uuid(q,"pipeline_id")?).fetch_one(pool).await?;
            let origin: Value = serde_json::from_str(&s)?;
            ensure!(origin["installation"] == inst, "site");
            Ok(origin)
        }
        "m10-receipt" | "m10-ack-result" => {
            let req = uuid(q, "request_id")?;
            let row = sqlx::query(
                "SELECT decision_id,receipt_id,outcome,ack FROM m10_reports WHERE request_id=?",
            )
            .bind(req)
            .fetch_one(pool)
            .await?;
            let message = json!({"action":"machine-result","decision_id":row.try_get::<String,_>(0)?,
                "request_id":req,"receipt_id":row.try_get::<String,_>(1)?,"outcome":row.try_get::<String,_>(2)?});
            if op == "m10-ack-result" {
                ensure!(q["message"] == message, "receipt");
                sqlx::query("UPDATE m10_reports SET ack=1 WHERE request_id=?")
                    .bind(req)
                    .execute(pool)
                    .await?;
                return Ok(json!({"ok":true}));
            }
            let grant:Option<String>=sqlx::query_scalar("SELECT json_extract(origin,'$.grant_id') FROM m10_origins WHERE pipeline_id=?
                 UNION ALL SELECT json_extract(binding,'$.grant_id') FROM m10_delivery WHERE request_id=?")
                .bind(field(&message,"receipt_id")?).bind(req).fetch_optional(pool).await?;
            Ok(json!({"message":message,"ack":row.try_get::<bool,_>(3)?,"grant_id":grant}))
        }
        _ => delivery(pool, q, op).await,
    }
}

pub(super) async fn publisher(
    pool: &SqlitePool,
    q: &Value,
    inst: &str,
    project: &str,
    actor: &str,
) -> Result<()> {
    m10_ready(pool, inst).await?;
    let data:String=sqlx::query_scalar("SELECT binding FROM m10_delivery WHERE request_id=? AND decision_id=? AND phase='preparing'")
        .bind(uuid(q,"request_id")?).bind(uuid(q,"decision_id")?).fetch_one(pool).await?;
    let binding: Value = serde_json::from_str(&data)?;
    let a = &binding["params"];
    ensure!(
        binding["executor_id"] == actor
            && binding["project"] == project
            && binding["installation"] == inst
            && a["channel"] == q["channel"]
            && a["assignment_id"] == q["event"]
            && a["run_id"] == q["run"]
            && a["attempt_id"] == q["attempt"]
            && a["sha256"] == q["sha256"],
        "wrong delivery"
    );
    Ok(())
}

async fn delivery(pool: &SqlitePool, q: &Value, op: &str) -> Result<Value> {
    let req = uuid(q, "request_id")?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if op == "delivery-status" {
        let r =
            sqlx::query("SELECT phase,external_id,binding FROM m10_delivery WHERE request_id=?")
                .bind(req)
                .fetch_one(&mut *tx)
                .await?;
        return Ok(
            json!({"phase":r.try_get::<String,_>(0)?,"external_id":r.try_get::<Option<String>,_>(1)?,
            "binding":serde_json::from_str::<Value>(r.get(2))?}),
        );
    }
    let b = &q["binding"];
    ensure!(
        b["installation"] == q["installation"] && b["request_id"] == req,
        "delivery identity"
    );
    let data = b.to_string();
    let decision = uuid(b, "decision_id")?;
    let phase = match op {
        "delivery-intent" | "delivery-sending" => {
            let a = &b["params"];
            let deadline = q["deadline"].as_i64().context("deadline")?;
            fresh(deadline)?;
            ensure!(a["channel"] == "qa", "channel");
            sqlx::query("SELECT 1 FROM channel_heads h JOIN channel_events e ON h.id=e.id
                JOIN deliverable d ON d.run_id=e.run_id AND d.attempt_id=e.attempt_id AND d.project=e.project
                AND d.package=e.package AND d.size=e.size AND d.sha256=e.sha256
                WHERE h.project=? AND h.channel='qa' AND e.project=h.project AND e.channel=h.channel AND
                e.id=? AND d.pipeline_id=? AND e.run_id=? AND e.attempt_id=? AND e.package=? AND e.size=? AND e.sha256=?")
                .bind(field(b,"project")?).bind(uuid(a,"assignment_id")?).bind(uuid(a,"pipeline_id")?)
                .bind(uuid(a,"run_id")?).bind(uuid(a,"attempt_id")?).bind(field(a,"path")?)
                .bind(a["size"].as_i64().context("size")?).bind(field(a,"sha256")?).fetch_one(&mut *tx).await?;
            let phase = if op == "delivery-intent" {
                sqlx::query("INSERT INTO m10_delivery(request_id,decision_id,recipient,binding,phase) VALUES(?,?,?,?,'preparing')")
                    .bind(req).bind(decision).bind(field(b,"recipient")?).bind(&data).execute(&mut *tx).await?;
                "preparing"
            } else {
                let n=sqlx::query("UPDATE m10_delivery SET phase='sending' WHERE request_id=? AND binding=? AND phase='preparing'")
                    .bind(req).bind(&data).execute(&mut *tx).await?.rows_affected();
                ensure!(n == 1, "conflict");
                "sending"
            };
            fresh(deadline)?;
            phase
        }
        "delivery-result" => {
            let phase = field(q, "phase")?;
            let external = q["external_id"].as_str();
            ensure!(
                matches!(phase, "uncertain" | "uploaded" | "reconciled" | "failed"),
                "phase"
            );
            let success = matches!(phase, "uploaded" | "reconciled");
            ensure!(
                success == external.is_some_and(|s| !s.is_empty() && s.len() <= 256),
                "external result"
            );
            let prev: String = sqlx::query_scalar(
                "SELECT phase FROM m10_delivery WHERE request_id=? AND binding=?",
            )
            .bind(req)
            .bind(data)
            .fetch_one(&mut *tx)
            .await?;
            ensure!(
                matches!(
                    (prev.as_str(), phase),
                    ("preparing", "failed")
                        | (
                            "sending",
                            "uploaded" | "uncertain" | "reconciled" | "failed"
                        )
                        | ("uncertain", "reconciled" | "failed")
                ),
                "transition"
            );
            sqlx::query("UPDATE m10_delivery SET phase=?, external_id=? WHERE request_id=?")
                .bind(phase)
                .bind(external)
                .bind(req)
                .execute(&mut *tx)
                .await?;
            if phase != "uncertain" {
                sqlx::query("INSERT INTO m10_reports(request_id,decision_id,receipt_id,outcome) VALUES(?,?,?,?)")
                    .bind(req).bind(decision).bind(if success {req}else{decision})
                    .bind(if success {"completed"} else {"cancelled"}).execute(&mut *tx).await?;
            }
            phase
        }
        _ => anyhow::bail!("operation"),
    };
    tx.commit().await?;
    Ok(json!({"phase":phase}))
}
