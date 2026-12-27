use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use futures_util::{StreamExt, TryStreamExt, stream};
use sha2::{Digest, Sha256};
use smelter_protocol::{Capabilities, Registered, Run, Token};
mod contacts;
mod pipelines;
#[cfg(test)]
mod psina_tests;
pub(super) use pipelines::{
    Dispatch, MigrationDenied, accelerator_match, compatible, extension_support, supports,
};
use sqlx::{
    Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow},
};
use uuid::Uuid;

pub(super) struct Store {
    pub(super) block_accelerator_migration: bool,
    contacts: contacts::Contacts,
    pub(super) pool: SqlitePool,
    pub(super) readers: SqlitePool,
    log_readers: SqlitePool,
    pub(super) tails: super::log_tail::Tails,
    #[cfg(feature = "log-timing")]
    pub(super) log_timing: super::log_timing::Timing,
    pub(super) logs: PathBuf,
    // Protect the gap between persisting a blob and recording its first SQL reference.
    pub(super) retention: tokio::sync::RwLock<()>,
}

pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub(super) fn secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

pub(super) fn digest(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

// The full Hello belongs only to the scheduler. The immutable pipeline plan
// already identifies the modules used by a job. Apply on read too for 1.1.0.
fn history_environment(c: &Capabilities) -> Capabilities {
    Capabilities {
        os: c.os.clone(),
        labels: c.labels.clone(),
        tools: c.tools.clone(),
        memory_mb: c.memory_mb,
        disk_mb: c.disk_mb,
        gpu: c.gpu,
        m2: c.m2,
        isolation: c.isolation,
        ..Default::default()
    }
}

fn listed_run(row: SqliteRow) -> Result<Run> {
    let project = row.try_get("project")?;
    run(row, project)
}

fn run(row: SqliteRow, project: Option<String>) -> Result<Run> {
    Ok(Run {
        project,
        accelerator: row
            .try_get::<Option<&str>, _>("accelerator")?
            .map(serde_json::from_str)
            .transpose()?,
        acceleration: row
            .try_get::<Option<&str>, _>("acceleration")?
            .map(serde_json::from_str)
            .transpose()?,
        pipeline_id: row.try_get("pipeline_id")?,
        name: row.try_get("name")?,
        agent_id: row.try_get("agent_id")?,
        capabilities: row
            .try_get::<Option<&str>, _>("capabilities")?
            .map(serde_json::from_str)
            .transpose()?
            .as_ref()
            .map(history_environment),
        run_id: row.try_get("run_id")?,
        job_id: row.try_get("job_id")?,
        attempt_id: row.try_get("attempt_id")?,
        command: serde_json::from_str(row.try_get("command")?)?,
        status: serde_json::from_value(serde_json::Value::String(row.try_get("status")?))?,
        exit_code: row.try_get("exit_code")?,
        reason: row.try_get("reason")?,
        created_at: row.try_get("created_at")?,
    })
}

impl Store {
    pub(super) async fn open(dir: &Path) -> Result<Self> {
        Self::open_inner(dir, false).await
    }

    pub(super) async fn open_psina(dir: &Path) -> Result<Self> {
        // psina::serve has already inspected the cold WAL before loading
        // credentials. Recheck the live transaction in open_inner.
        Self::open_inner(dir, true).await
    }

    async fn open_inner(dir: &Path, bridge: bool) -> Result<Self> {
        let options = SqliteConnectOptions::new()
            .filename(dir.join("smelter.db"))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal);
        // Keep one writer for M0. SQLite operations are short and the log
        // stream never holds a database connection.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        let mut tx = pool.begin().await?;
        let linked = smelter_db::check_open(&mut tx, bridge).await?;
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut *tx)
            .await?;
        if linked && matches!(version, 9 | 10) {
            super::psina::return_to_local(&mut tx, false).await?;
        }
        if version == 0 {
            sqlx::raw_sql(include_str!("001_initial.sql"))
                .execute(&mut *tx)
                .await?;
        }
        if version < 2 {
            sqlx::raw_sql(include_str!("002_pipelines.sql"))
                .execute(&mut *tx)
                .await?;
        }
        if version < 3 {
            sqlx::raw_sql(include_str!("003_green.sql"))
                .execute(&mut *tx)
                .await?;
        }
        if version < 5 {
            sqlx::raw_sql(include_str!("005_checks.sql"))
                .execute(&mut *tx)
                .await?;
        }
        if version < 6 {
            sqlx::query("ALTER TABLE pipelines ADD COLUMN project TEXT")
                .execute(&mut *tx)
                .await?;
            sqlx::raw_sql(include_str!("006_diagnostics.sql"))
                .execute(&mut *tx)
                .await?;
        }
        if version < 7 {
            sqlx::raw_sql(include_str!("007_projects.sql"))
                .execute(&mut *tx)
                .await?;
        }
        if version < 8 {
            sqlx::raw_sql(include_str!("008_game.sql"))
                .execute(&mut *tx)
                .await?;
        }
        super::artifacts::init(&mut tx).await?;
        if version < 9 {
            sqlx::raw_sql(include_str!("009_channels.sql"))
                .execute(&mut *tx)
                .await?;
        }
        // Additive for ordinary installations. The first accelerated plan
        // atomically raises user_version to prevent older servers reading it.
        if !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('runs') WHERE name='accelerator')",
        )
        .fetch_one(&mut *tx)
        .await?
        {
            sqlx::raw_sql(
                "ALTER TABLE runs ADD COLUMN accelerator TEXT;
                           ALTER TABLE runs ADD COLUMN acceleration TEXT;",
            )
            .execute(&mut *tx)
            .await?;
        }
        // The unique current_run index excludes prior attempts. Install this
        // additive index on existing schema 9 databases too, including 1.0.1.
        sqlx::query("CREATE INDEX IF NOT EXISTS run_history ON runs(pipeline_id)")
            .execute(&mut *tx)
            .await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS pipeline_project ON pipelines(project)")
            .execute(&mut *tx)
            .await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS channel_timeline ON channel_events(project,seq)")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS agent_drain (
                     agent_id TEXT PRIMARY KEY NOT NULL REFERENCES agents(id))",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::raw_sql(include_str!("deployments.sql"))
            .execute(&mut *tx)
            .await?;
        // Optional telemetry only. Older schema 9 servers can ignore this table.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS agent_contacts (
                 agent_id TEXT PRIMARY KEY NOT NULL REFERENCES agents(id),
                 last_seen_ms INTEGER NOT NULL)",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE agents SET capabilities=NULL")
            .execute(&mut *tx)
            .await?;
        let attempts = sqlx::query_scalar::<_, String>(
            "SELECT attempt_id FROM runs WHERE status IN ('running','cancelling')",
        )
        .fetch_all(&mut *tx)
        .await?;
        for id in attempts {
            pipelines::lost(&mut tx, &id, "server restarted").await?;
        }
        super::artifacts::ingest::recover(&mut tx, &dir.join("artifacts"), None).await?;
        tx.commit().await?;
        let logs = dir.join("logs");
        tokio::fs::create_dir_all(&logs).await?;
        // A slow history export can occupy both snapshot readers. Give short
        // log lookups their own bounded, lazy WAL readers, independent of the
        // writer used by scheduling, cancellation and job completion.
        let readonly = || {
            SqlitePoolOptions::new()
                .max_connections(2)
                .acquire_timeout(std::time::Duration::from_secs(3))
                .connect_lazy_with(
                    SqliteConnectOptions::new()
                        .filename(dir.join("smelter.db"))
                        .read_only(true),
                )
        };
        Ok(Self {
            block_accelerator_migration: false,
            contacts: Default::default(),
            pool,
            readers: readonly(),
            log_readers: readonly(),
            tails: Default::default(),
            #[cfg(feature = "log-timing")]
            log_timing: Default::default(),
            logs,
            retention: Default::default(),
        })
    }

    pub(super) fn log_path(&self, run_id: &str) -> PathBuf {
        self.logs.join(format!("{run_id}.log"))
    }

    pub(super) fn use_tails(&self) -> bool {
        #[cfg(feature = "log-timing")]
        return self.log_timing.mode == "tail";
        #[cfg(not(feature = "log-timing"))]
        true
    }

    pub(super) async fn lookup_log(&self, id: &str) -> Result<Option<PathBuf>> {
        #[cfg(feature = "log-timing")]
        if self.log_timing.mode == "writer" {
            return Ok(self.get(id).await?.map(|run| self.log_path(&run.run_id)));
        }
        // Resolve through the primary key; never join a raw URL component to logs.
        let stored: Option<String> = sqlx::query_scalar("SELECT run_id FROM runs WHERE run_id=?")
            .bind(id)
            .fetch_optional(&self.log_readers)
            .await?;
        Ok(stored.map(|key| self.log_path(&key)))
    }

    pub(super) async fn issue(&self) -> Result<Token> {
        let token = secret();
        let now = now_ms();
        sqlx::query("DELETE FROM enrollments WHERE expires_at <= ?")
            .bind(now)
            .execute(&self.pool)
            .await?;
        sqlx::query("INSERT INTO enrollments VALUES (?, ?)")
            .bind(digest(&token))
            .bind(now + 600_000)
            .execute(&self.pool)
            .await?;
        Ok(Token { token })
    }

    pub(super) async fn register(&self, token: &str) -> Result<Option<Registered>> {
        let mut tx = self.pool.begin().await?;
        let deleted = sqlx::query("DELETE FROM enrollments WHERE digest=? AND expires_at > ?")
            .bind(digest(token))
            .bind(now_ms())
            .execute(&mut *tx)
            .await?;
        if deleted.rows_affected() != 1 {
            return Ok(None);
        }
        let agent_id = Uuid::new_v4().to_string();
        let token = secret();
        sqlx::query("INSERT INTO agents(id,digest) VALUES (?, ?)")
            .bind(&agent_id)
            .bind(digest(&token))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Some(Registered { agent_id, token }))
    }

    pub(super) async fn agent(&self, token: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT id FROM agents WHERE digest=?")
            .bind(digest(token))
            .fetch_optional(&self.pool)
            .await?)
    }

    pub(super) async fn enqueue(&self, command: &[String]) -> Result<Run> {
        run(sqlx::query("INSERT INTO runs (run_id,job_id,command,created_at,status) VALUES (?,?,?,?,'queued') RETURNING *")
            .bind(Uuid::new_v4().to_string())
            .bind(Uuid::new_v4().to_string())
            .bind(serde_json::to_string(command)?)
            .bind(now_ms())
            .fetch_one(&self.pool).await?, None)
    }

    pub(super) async fn export(&self, before: Option<String>) -> Result<axum::body::Body> {
        self.export_history(move |reader| {
            sqlx::query(
                "SELECT r.*,p.project FROM runs r LEFT JOIN pipelines p USING(pipeline_id)
                 WHERE r.rowid < CASE WHEN ? IS NULL THEN 9223372036854775807
                 ELSE (SELECT rowid FROM runs WHERE run_id=?) END ORDER BY r.rowid DESC",
            )
            .bind(before.clone())
            .bind(before)
            .fetch(reader)
            .map(|row| listed_run(row?))
            .boxed()
        })
        .await
    }

    // Send an unbounded JSON export in chunks from a single WAL snapshot.
    // Backpressure must never hold the scheduler's only writer. A wall clock
    // timeout releases the reader even if the client stops reading entirely.
    pub(super) async fn export_history<T: serde::Serialize + Send + 'static>(
        &self,
        fetch: impl for<'a> FnOnce(&'a mut sqlx::SqliteConnection) -> stream::BoxStream<'a, Result<T>>
        + Send
        + 'static,
    ) -> Result<axum::body::Body> {
        let mut reader = self.readers.acquire().await?;
        let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(2);
        tokio::spawn(async move {
            let write = async {
                let mut rows = fetch(&mut reader);
                let mut chunk = vec![b'['];
                let mut first = true;
                while let Some(row) = rows.try_next().await? {
                    if !first {
                        chunk.push(b',');
                    }
                    first = false;
                    serde_json::to_writer(&mut chunk, &row)?;
                    if chunk.len() >= 65536
                        && sender.send(Ok(std::mem::take(&mut chunk))).await.is_err()
                    {
                        return Ok::<_, anyhow::Error>(());
                    }
                }
                chunk.push(b']');
                let _ = sender.send(Ok(chunk)).await;
                Ok(())
            };
            let result = tokio::time::timeout(std::time::Duration::from_secs(60), write).await;
            drop(reader);
            if !matches!(result, Ok(Ok(()))) {
                let _ = sender
                    .send(Err(std::io::Error::other("history export interrupted")))
                    .await;
            }
        });
        Ok(axum::body::Body::from_stream(stream::unfold(
            receiver,
            |mut rx| async move { rx.recv().await.map(|item| (item, rx)) },
        )))
    }

    pub(super) async fn list(
        &self,
        limit: u32,
        before: Option<String>,
        include_active: bool,
    ) -> Result<Vec<Run>> {
        // Bound browser polling without hiding older jobs still in the queue.
        // Seek by rowid so new inserts cannot shift a subsequent page.
        let rows = if include_active {
            "SELECT r.*,p.project FROM runs r LEFT JOIN pipelines p USING(pipeline_id)
            WHERE r.rowid IN (
                SELECT rowid FROM (SELECT rowid AS rowid FROM runs WHERE rowid < ? ORDER BY rowid DESC LIMIT ?)
                UNION SELECT rowid FROM runs WHERE status IN ('queued','running','cancelling')
            ) ORDER BY r.rowid DESC"
        } else {
            "SELECT r.*,p.project FROM runs r LEFT JOIN pipelines p USING(pipeline_id)
             WHERE r.rowid < ? ORDER BY r.rowid DESC LIMIT ?"
        };
        let mut reader = self.readers.acquire().await?;
        let cursor = match before {
            Some(id) => sqlx::query_scalar("SELECT rowid FROM runs WHERE run_id=?")
                .bind(id)
                .fetch_optional(&mut *reader)
                .await?
                .unwrap_or(0_i64),
            None => i64::MAX,
        };
        sqlx::query(rows)
            .bind(cursor)
            .bind(i64::from(limit))
            .fetch_all(&mut *reader)
            .await?
            .into_iter()
            .map(listed_run)
            .collect()
    }

    pub(super) async fn get(&self, id: &str) -> Result<Option<Run>> {
        sqlx::query(
            "SELECT r.*,p.project FROM runs r LEFT JOIN pipelines p USING(pipeline_id) WHERE r.run_id=?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .map(listed_run)
        .transpose()
    }

    pub(super) async fn cancel(&self, id: &str) -> Result<Option<Run>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE runs SET status=CASE status WHEN 'queued' THEN 'cancelled' ELSE 'cancelling' END, reason='cancel requested' WHERE run_id=? AND status IN ('queued','running')")
            .bind(id).execute(&mut *tx).await?;
        pipelines::propagate(&mut tx).await?;
        tx.commit().await?;
        self.get(id).await
    }

    #[cfg(test)]
    pub(super) async fn finish(
        &self,
        attempt: &str,
        code: Option<i32>,
        reason: Option<&str>,
    ) -> Result<()> {
        self.finish_attempt(attempt, code, reason, None).await
    }

    #[cfg(test)]
    pub(super) async fn finish_attempt(
        &self,
        attempt: &str,
        code: Option<i32>,
        reason: Option<&str>,
        acceleration: Option<&smelter_protocol::Acceleration>,
    ) -> Result<()> {
        self.finish_attempt_bound(attempt, code, reason, acceleration, None)
            .await
    }

    pub(super) async fn finish_attempt_bound(
        &self,
        attempt: &str,
        code: Option<i32>,
        reason: Option<&str>,
        acceleration: Option<&smelter_protocol::Acceleration>,
        worker: Option<&super::managed_worker::Binding>,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE runs SET status=CASE
            WHEN reason='timeout' THEN 'failed'
            WHEN status='cancelling' THEN 'cancelled'
            WHEN ?=0 AND ? IS NULL THEN 'succeeded' ELSE 'failed' END,
            exit_code=?, reason=COALESCE(reason,?),
            acceleration=CASE WHEN accelerator IS NOT NULL THEN ? END
            WHERE attempt_id=? AND status IN ('running','cancelling')",
        )
        .bind(code)
        .bind(reason)
        .bind(code)
        .bind(reason)
        .bind(acceleration.map(serde_json::to_string).transpose()?)
        .bind(attempt)
        .execute(&mut *tx)
        .await?;
        pipelines::propagate(&mut tx).await?;
        if let Some(binding) = worker {
            binding.live(attempt)?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn lost(&self, attempt: &str) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        pipelines::lost(&mut tx, attempt, "agent session lost").await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smelter_protocol::Status;

    async fn enroll(store: &Store) -> Result<String> {
        let issued = store.issue().await?;
        let agent = store.register(&issued.token).await?.unwrap();
        Ok(agent.agent_id)
    }

    #[tokio::test]
    async fn registration_is_single_use_and_expires() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Store::open(dir.path()).await?;
        let expired = db.issue().await?;
        sqlx::query("UPDATE enrollments SET expires_at=0")
            .execute(&db.pool)
            .await?;
        assert!(db.register(&expired.token).await?.is_none());

        let issued = db.issue().await?;
        let (one, two) = tokio::try_join!(db.register(&issued.token), db.register(&issued.token))?;
        let agent = one.xor(two).expect("exactly one enrollment must succeed");
        assert!(db.agent(&issued.token).await?.is_none());
        assert_eq!(db.agent(&agent.token).await?, Some(agent.agent_id));
        db.pool.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn one_assignment_per_run_and_per_agent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Store::open(dir.path()).await?;
        let a = enroll(&db).await?;
        let b = enroll(&db).await?;
        let run = db.enqueue(&["echo".into()]).await?;
        let (one, two) = tokio::try_join!(db.assign(&a), db.assign(&b))?;
        let busy = if one.is_some() { &a } else { &b };
        let assigned = one.xor(two).expect("one assignment");
        assert_eq!(assigned.run_id, run.run_id);
        let another = db.enqueue(&["other".into()]).await?;
        assert!(db.assign(busy).await?.is_none());

        assert_eq!(
            db.cancel(&run.run_id).await?.unwrap().status,
            Status::Cancelling
        );
        let attempt = assigned.attempt_id.unwrap();
        db.finish(&attempt, Some(0), None).await?;
        assert_eq!(
            db.get(&run.run_id).await?.unwrap().status,
            Status::Cancelled
        );
        let next = db.assign(busy).await?.unwrap();
        assert_eq!(next.run_id, another.run_id);
        db.finish(&attempt, Some(7), None).await?;
        assert_eq!(
            db.get(&another.run_id).await?.unwrap().status,
            Status::Running
        );
        let second = next.attempt_id.unwrap();
        db.finish(&second, Some(12), None).await?;
        db.finish(&second, Some(0), None).await?;
        let failed = db.cancel(&another.run_id).await?.unwrap();
        assert_eq!(failed.status, Status::Failed);
        assert_eq!(failed.exit_code, Some(12));
        db.pool.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn restart_never_reissues_lost_attempts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Store::open(dir.path()).await?;
        let agent = enroll(&db).await?;
        db.enqueue(&["build".into()]).await?;
        let run = db.assign(&agent).await?.unwrap();
        let pending = db.enqueue(&["next".into()]).await?;
        db.pool.close().await;
        let db = Store::open(dir.path()).await?;
        db.finish(&run.attempt_id.unwrap(), Some(0), None).await?;
        assert_eq!(db.get(&run.run_id).await?.unwrap().status, Status::Lost);
        assert_eq!(db.assign(&agent).await?.unwrap().run_id, pending.run_id);
        db.pool.close().await;
        Ok(())
    }
}
