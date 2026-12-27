//! Trusted-pipe transition journal. Only the authenticated host can supply
//! PSina confirmation. HTTP, shared keys and regular workers have no route here.
use super::{digest, field, uuid};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, SqlitePool};
use uuid::Uuid;

const CONTROL: &str = "
CREATE TABLE IF NOT EXISTS psina_control(
 id INTEGER PRIMARY KEY CHECK(id=1), phase TEXT NOT NULL, ready INTEGER NOT NULL,
 generation INTEGER NOT NULL, sequence INTEGER NOT NULL, inventory_id TEXT NOT NULL,
 proof_hash TEXT NOT NULL, report_hash TEXT NOT NULL, target TEXT NOT NULL,
 recovery_id TEXT, prepared_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS m10_mode_log(
 operation INTEGER PRIMARY KEY, inventory_id TEXT NOT NULL, generation INTEGER NOT NULL, sequence INTEGER NOT NULL,
 phase TEXT NOT NULL, proof_hash TEXT NOT NULL, report TEXT NOT NULL,
 recorded_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec')*1000 AS INTEGER)));
CREATE INDEX IF NOT EXISTS m10_inventory ON m10_mode_log(inventory_id);
CREATE TABLE IF NOT EXISTS m10_maintenance(
 id INTEGER PRIMARY KEY, action TEXT NOT NULL, evidence TEXT NOT NULL,
 recorded_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec')*1000 AS INTEGER)));
";

pub(super) async fn enabled(db: &mut SqliteConnection) -> Result<bool> {
    exists(db, "psina_control").await
}
async fn exists(db: &mut SqliteConnection, name: &str) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
    )
    .bind(name)
    .fetch_one(db)
    .await?)
}

pub(super) async fn restart(pool: &SqlitePool) -> Result<()> {
    let mut db = pool.acquire().await?;
    if enabled(&mut db).await? {
        sqlx::query("UPDATE psina_control SET ready=0 WHERE ready<>0")
            .execute(&mut *db)
            .await?;
    }
    Ok(())
}

async fn install(db: &mut SqliteConnection) -> Result<()> {
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut *db)
        .await?;
    let sql = match version {
        9 | 1009 | 2009 => "PRAGMA user_version=2009",
        10 | 1010 | 2010 => "PRAGMA user_version=2010",
        _ => anyhow::bail!("unsupported PSina source"),
    };
    sqlx::raw_sql(CONTROL).execute(&mut *db).await?;
    sqlx::query(sql).execute(db).await?;
    Ok(())
}

// Reusing a prior session or continuing a delivery across the boundary
// would let an old grant act under a different mode.
async fn fence(db: &mut SqliteConnection) -> Result<()> {
    if exists(db, "m10_members").await? {
        sqlx::query("DELETE FROM m10_members")
            .execute(&mut *db)
            .await?;
    }
    if exists(db, "m10_delivery").await? {
        sqlx::query(
            "UPDATE m10_delivery SET phase='uncertain' WHERE phase IN ('preparing','sending')",
        )
        .execute(&mut *db)
        .await?;
    }
    Ok(())
}

// Only called on a private snapshot or restore, in the revocation transaction.
// A copied credential cannot reactivate the directory. Require the current
// installation to confirm the new recovery ID before accepting even shared keys.
pub(in crate::server) async fn recover(db: &mut SqliteConnection) -> Result<String> {
    install(db).await?;
    let recovery_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO psina_control SELECT 1,'recovery',0,0,0,'','','',mode,?,0 FROM psina_state WHERE id=1
         ON CONFLICT(id) DO UPDATE SET phase='recovery',ready=0,recovery_id=excluded.recovery_id,target=excluded.target")
        .bind(&recovery_id).execute(&mut *db).await?;
    fence(db).await?;
    let report = inspect(db).await?;
    sqlx::query(
        "INSERT INTO m10_mode_log(inventory_id,generation,sequence,phase,proof_hash,report)
        SELECT recovery_id,generation,sequence,phase,proof_hash,? FROM psina_control",
    )
    .bind(report.to_string())
    .execute(db)
    .await?;
    Ok(recovery_id)
}

async fn inspect(db: &mut SqliteConnection) -> Result<Value> {
    let s = sqlx::query("SELECT installation,mode,pilot FROM psina_state WHERE id=1")
        .fetch_one(&mut *db)
        .await?;
    let runs: String = sqlx::query_scalar(
        "SELECT json_group_array(json_object(
      'run_id',run_id,'attempt_id',attempt_id,'state',status,'source',
      CASE WHEN pipeline_id IN (SELECT pipeline_id FROM psina_jobs) THEN 'psina' ELSE 'local' END))
      FROM (SELECT * FROM runs WHERE status IN ('queued','running','cancelling') ORDER BY run_id)",
    )
    .fetch_one(&mut *db)
    .await?;
    let deliveries:String=sqlx::query_scalar("SELECT json_group_array(operation) FROM (SELECT operation FROM deployment_log WHERE status IN ('queued','pending')
         AND seq IN (SELECT max(seq) FROM deployment_events GROUP BY project,target) ORDER BY seq)")
      .fetch_one(&mut *db).await?;
    let pending_checks: i64 =
        sqlx::query_scalar("SELECT count(*) FROM check_outbox WHERE phase IN ('queued','pending')")
            .fetch_one(&mut *db)
            .await?;
    let pending_events: i64 = if exists(db, "event_targets").await? {
        sqlx::query_scalar(
            "SELECT count(*) FROM event_targets WHERE skipped=0 AND pipeline_id IS NULL",
        )
        .fetch_one(&mut *db)
        .await?
    } else {
        0
    };
    let active: String = if exists(db, "m10_delivery").await? {
        sqlx::query_scalar(
            "SELECT json_group_array(request_id) FROM (SELECT request_id FROM m10_delivery
          WHERE phase IN ('preparing','sending','uncertain') ORDER BY request_id)",
        )
        .fetch_one(&mut *db)
        .await?
    } else {
        "[]".to_owned()
    };
    let leases: String = if exists(db, "m10_worker_leases").await? {
        sqlx::query_scalar(
            "SELECT json_group_array(lease_id) FROM (SELECT lease_id FROM m10_worker_leases
          JOIN runs USING(run_id) WHERE status IN ('running','cancelling') ORDER BY lease_id)",
        )
        .fetch_one(&mut *db)
        .await?
    } else {
        "[]".to_owned()
    };
    let invites: i64 = sqlx::query_scalar("SELECT count(*) FROM enrollments")
        .fetch_one(&mut *db)
        .await?;
    let agents: i64 =
        sqlx::query_scalar("SELECT count(*) FROM agents WHERE digest NOT LIKE 'revoked:%'")
            .fetch_one(&mut *db)
            .await?;
    let report = json!({"runs":serde_json::from_str::<Value>(&runs)?,"leases":serde_json::from_str::<Value>(&leases)?,
        "deliveries":serde_json::from_str::<Value>(&deliveries)?,"managed_deliveries":serde_json::from_str::<Value>(&active)?,
        "invitations":invites,"agents":agents,"pending_checks":pending_checks,"pending_events":pending_events});
    let schema: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut *db)
        .await?;
    let mut result = json!({"installation":s.try_get::<String,_>(0)?,"mode":s.try_get::<String,_>(1)?,
        "pilot":serde_json::from_str::<Value>(s.try_get(2)?)?,"schema":schema,"phase":"f14","ready":false,
        "report_hash":digest(&report.to_string()),"report":report});
    if enabled(db).await? {
        let c = sqlx::query("SELECT * FROM psina_control WHERE id=1")
            .fetch_one(db)
            .await?;
        for key in ["inventory_id", "phase", "target"] {
            result[key] = json!(c.try_get::<String, _>(key)?);
        }
        for key in ["generation", "sequence"] {
            result[key] = json!(c.try_get::<i64, _>(key)?);
        }
        result["ready"] = json!(c.try_get::<bool, _>("ready")?);
        result["recovery_id"] = json!(c.try_get::<Option<String>, _>("recovery_id")?);
    }
    Ok(result)
}

fn number(q: &Value, key: &str) -> Result<i64> {
    q[key]
        .as_i64()
        .filter(|v| (0..=9_007_199_254_740_991).contains(v))
        .context("invalid counter")
}
fn proof(q: &Value) -> Result<String> {
    let target = field(q, "mode")?;
    let pilot = q["pilot"].as_array().context("pilot")?;
    ensure!(
        q["capability"] == "smelter.m10.v1"
            && q["owner_confirmed"] == true
            && q["local_confirmed"] == true
            && matches!(target, "pilot" | "managed" | "standalone")
            && (target == "pilot") != pilot.is_empty()
            && pilot
                .iter()
                .all(|v| v.as_str().is_some_and(|s| !s.is_empty()))
            && pilot.windows(2).all(|p| p[0].as_str() < p[1].as_str())
            && number(q, "last_ack")? <= number(q, "sequence")?,
        "unconfirmed PSina mode"
    );
    Ok(digest(
        &json!([
            field(q, "installation")?,
            target,
            pilot,
            uuid(q, "inventory_id")?,
            number(q, "generation")?,
            q["sequence"]
        ])
        .to_string(),
    ))
}

async fn prepare(db: &mut SqliteConnection, q: &Value, current: &Value, hash: &str) -> Result<()> {
    let id = uuid(q, "inventory_id")?;
    ensure!(
        q["report_hash"] == current["report_hash"],
        "stale inventory"
    );
    let phase = field(current, "phase")?;
    if phase == "prepared" {
        // A crash can outlast the inventory window. Resuming the same
        // operation then needs explicit fresh, matching local review.
        if q.get("captured_at").is_some() {
            let at = number(q, "captured_at")?;
            ensure!(
                (0..300_000).contains(&(crate::server::store::now_ms() - at)),
                "expired inventory"
            );
            sqlx::query(
                "UPDATE psina_control SET prepared_at=? WHERE proof_hash=? AND report_hash=?",
            )
            .bind(at)
            .bind(hash)
            .bind(field(q, "report_hash")?)
            .execute(&mut *db)
            .await?;
        }
        sqlx::query("SELECT id FROM psina_control WHERE proof_hash=? AND report_hash=?")
            .bind(hash)
            .bind(field(q, "report_hash")?)
            .fetch_one(db)
            .await?;
        return Ok(());
    }
    let old = field(current, "mode")?;
    let target = field(q, "mode")?;
    let now = crate::server::store::now_ms();
    let at = q
        .get("captured_at")
        .map(|_| number(q, "captured_at"))
        .transpose()?
        .unwrap_or(now);
    ensure!((0..300_000).contains(&(now - at)), "expired inventory");
    if phase == "f14" {
        ensure!(
            old == "standalone"
                && target == "pilot"
                && !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM psina_jobs)")
                    .fetch_one(&mut *db)
                    .await?,
            "existing PSina state requires offline import"
        );
        install(db).await?;
    } else {
        ensure!(
            matches!(phase, "applied" | "recovery")
                && number(q, "generation")? >= number(current, "generation")?
                && number(q, "sequence")? >= number(current, "sequence")?,
            "stale snapshot"
        );
        if phase == "recovery" {
            ensure!(
                q["recovery_verified"] == true
                    && q["recovery_id"] == current["recovery_id"]
                    && current["recovery_id"].is_string()
                    && old == target
                    && current["pilot"] == q["pilot"],
                "recovery confirmation required"
            );
        } else {
            ensure!(
                number(q, "sequence")? > number(current, "sequence")?
                    && (target != "managed" || old == "pilot")
                    && (target != old || q["pilot"] != current["pilot"]),
                "invalid transition"
            );
        }
        if phase != "recovery" || q["inventory_id"] != current["inventory_id"] {
            ensure!(
                !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM m10_mode_log WHERE inventory_id=?)"
                )
                .bind(id)
                .fetch_one(&mut *db)
                .await?,
                "consumed inventory"
            );
        }
    }
    for id in q["pilot"].as_array().context("pilot")? {
        sqlx::query("SELECT 1 FROM psina_links WHERE installation=? AND local_id=?")
            .bind(field(q, "installation")?)
            .bind(id.as_str().context("pilot")?)
            .fetch_one(&mut *db)
            .await?;
    }
    let report = json!({"prior":old,"target":target,"pilot":q["pilot"],"report":current["report"],
        "installation":q["installation"],"owner_confirmed":true,"local_confirmed":true,"recovery_id":q["recovery_id"],
        "report_hash":q["report_hash"],"captured_at":at});
    sqlx::query(
        "INSERT INTO m10_mode_log(inventory_id,generation,sequence,phase,proof_hash,report)
      VALUES (?,?,?,'prepared',?,?)",
    )
    .bind(id)
    .bind(number(q, "generation")?)
    .bind(number(q, "sequence")?)
    .bind(hash)
    .bind(report.to_string())
    .execute(&mut *db)
    .await?;
    sqlx::query("INSERT OR REPLACE INTO psina_control VALUES(1,'prepared',0,?,?,?,?,?,?,NULL,?)")
        .bind(number(q, "generation")?)
        .bind(number(q, "sequence")?)
        .bind(id)
        .bind(hash)
        .bind(field(q, "report_hash")?)
        .bind(target)
        .bind(at)
        .execute(db)
        .await?;
    Ok(())
}

pub(super) async fn commit(db: &mut SqliteConnection, q: &Value) -> Result<()> {
    let hash = proof(q)?;
    let now = crate::server::store::now_ms();
    let cur = inspect(db).await?;
    let rows=sqlx::query("UPDATE psina_control SET phase='committed' WHERE phase='prepared' AND proof_hash=? AND report_hash=? AND ?-prepared_at BETWEEN 0 AND 299999")
        .bind(&hash).bind(field(&cur,"report_hash")?).bind(now).execute(&mut *db).await?;
    ensure!(rows.rows_affected() == 1, "stale transition");
    let sealed=sqlx::query("UPDATE m10_mode_log SET phase='committed' WHERE proof_hash=? AND phase='prepared' AND operation=(SELECT max(operation) FROM m10_mode_log)").bind(hash).execute(&mut *db).await?;
    ensure!(sealed.rows_affected() == 1, "missing PSina journal entry");
    if q["mode"] != "standalone" {
        super::return_to_local(db, true).await?;
    }
    fence(db).await
}

pub(super) async fn handle(pool: &SqlitePool, q: &Value) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let current = inspect(&mut tx).await?;
    ensure!(
        field(&current, "installation")? == field(q, "installation")?,
        "wrong installation"
    );
    match field(q, "op")? {
        "m10-inspect" => return Ok(current),
        "m10-prepare" => prepare(&mut tx, q, &current, &proof(q)?).await?,
        op @ ("m10-ack" | "m10-ready") => {
            let hash = proof(q)?;
            ensure!(
                q["sequence"] == q["last_ack"]
                    && q["mode"] == current["mode"]
                    && q["pilot"] == current["pilot"]
                    && q["inventory_id"] == current["inventory_id"],
                "unconfirmed snapshot"
            );
            let result = if op == "m10-ack" {
                sqlx::query("UPDATE psina_control SET ready=1, phase='applied' WHERE phase IN ('committed','applied') AND proof_hash=?")
                    .bind(&hash).execute(&mut *tx).await?
            } else {
                sqlx::query(
                    "UPDATE psina_control SET ready=1, generation=?, sequence=?, proof_hash=?
                  WHERE phase='applied' AND generation<=? AND sequence<=?",
                )
                .bind(number(q, "generation")?)
                .bind(number(q, "sequence")?)
                .bind(&hash)
                .bind(number(q, "generation")?)
                .bind(number(q, "sequence")?)
                .execute(&mut *tx)
                .await?
            };
            ensure!(result.rows_affected() == 1, "stale acknowledgement");
            let ack=sqlx::query("UPDATE m10_mode_log SET phase='applied' WHERE inventory_id=? AND phase IN ('committed','applied') AND operation=(SELECT max(operation) FROM m10_mode_log)")
                .bind(field(q,"inventory_id")?).execute(&mut *tx).await?;
            ensure!(ack.rows_affected() == 1, "missing PSina journal entry");
        }
        _ => anyhow::bail!("unsupported transition"),
    }
    let result = inspect(&mut tx).await?;
    tx.commit().await?;
    Ok(result)
}
