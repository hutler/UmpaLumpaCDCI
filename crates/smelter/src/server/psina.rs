//! Adapted from hutler/PSina adapters/smelter/server.patch (MIT, 6d813f7).
//! Private inherited pipes. The host checks OIDC, mTLS and local assignments.
//! No route on the HTTP listener accepts caller-supplied identity headers.
mod managed;
pub(super) mod mode_control;
mod packages;
use super::{Access, App, Role, Shared, Store, artifacts, channels, digest, projects};
use anyhow::{Context, Result, ensure};
use packages::Packages;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::{
    fs,
    io::{self, BufRead, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use uuid::Uuid;

pub(super) fn fresh(until: i64) -> Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
    ensure!(until > now && until <= now + 5000, "expired");
    Ok(())
}

pub(super) struct Ticket {
    id: String,
    fingerprint: String,
    actor: String,
    deadline: i64,
    origin: Option<Value>,
}

impl Ticket {
    pub(super) async fn record(&self, db: &mut SqliteConnection, pipeline: &str) -> Result<()> {
        sqlx::query("INSERT INTO psina_jobs VALUES(?,?,?,?)")
            .bind(&self.id)
            .bind(&self.fingerprint)
            .bind(&self.actor)
            .bind(pipeline)
            .execute(&mut *db)
            .await?;
        if let Some(origin) = &self.origin {
            managed::record(db, pipeline, origin).await?;
        }
        fresh(self.deadline)
    }
}

fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().filter(|s| !s.is_empty()).context("missing")
}
fn uuid<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    let s = field(v, k)?;
    ensure!(Uuid::parse_str(s)?.to_string() == s, "invalid id");
    Ok(s)
}

fn credentials(dir: &Path) -> Result<(String, String, Access)> {
    let admin = fs::read_to_string(dir.join("admin.token"))?;
    let reader = fs::read_to_string(dir.join("reader.token"))?;
    let (a, r) = (admin.trim(), reader.trim());
    ensure!(a.len() >= 32 && r.len() >= 32 && a != r, "credentials");
    Ok((digest(a), digest(r), Access::load(dir, a, r)?))
}

// Run in the mode transition transaction, and before scheduling on any linked
// standalone restart (including a directory previously returned by 1.4.0).
// Keep receipts for idempotent replays. A new decision gets a new pipeline.
pub(super) async fn return_to_local(db: &mut SqliteConnection, transition: bool) -> Result<()> {
    // A worker on 1.4.0 could already have picked up a step. Terminate its
    // attempt here before ordinary restart recovery can apply safe_retry.
    let retired = sqlx::query(
        "UPDATE runs SET status=CASE WHEN status='queued' THEN 'cancelled' ELSE 'lost' END,
         reason=CASE WHEN status='queued' THEN 'PSina mode ended; start a new build explicitly'
                     ELSE 'PSina mode ended; verify external effects before retry' END
         WHERE status IN ('queued','running','cancelling')
         AND pipeline_id IN (SELECT pipeline_id FROM psina_jobs)",
    )
    .execute(&mut *db)
    .await?
    .rows_affected();
    // A link by itself has no effect on existing workers. Older format-1
    // catalogues lack a record of revocation, so reconcile their job history
    // only once. Don't revoke newly enrolled local workers on every restart.
    let reconciled: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('psina_meta') WHERE name='reconciled')",
    )
    .fetch_one(&mut *db)
    .await?;
    let legacy_jobs = !reconciled
        && sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM psina_jobs)")
            .fetch_one(&mut *db)
            .await?;
    if transition || retired > 0 || legacy_jobs {
        super::operations::revoke_workers(db).await?;
    }
    if !reconciled {
        sqlx::query("ALTER TABLE psina_meta ADD COLUMN reconciled INTEGER NOT NULL DEFAULT 1")
            .execute(db)
            .await?;
    }
    Ok(())
}

async fn mode(app: &mut Shared, dir: &Path, q: &Value) -> Result<Value> {
    let new = field(q, "mode")?;
    let site = field(q, "installation")?;
    ensure!(matches!(new, "standalone" | "pilot" | "managed"), "mode");
    let pilot = q["pilot"].as_array().context("pilot")?;
    ensure!((new == "pilot") != pilot.is_empty(), "pilot");
    let mut tx = app.store.pool.begin().await?;
    let (old, installation): (String, Option<String>) =
        sqlx::query_as("SELECT mode,installation FROM psina_state WHERE id=1")
            .fetch_one(&mut *tx)
            .await?;
    if q["op"] == "m10-commit" {
        mode_control::commit(&mut tx, q).await?;
    } else {
        ensure!(
            !mode_control::enabled(&mut tx).await?,
            "PSina M10 transition required"
        );
    }
    ensure!(
        installation.as_deref().is_none_or(|x| x == site),
        "installation"
    );
    for id in pilot {
        let _: String = sqlx::query_scalar(
            "SELECT subject FROM psina_links WHERE local_id=? AND installation=?",
        )
        .bind(id.as_str().context("id")?)
        .bind(site)
        .fetch_one(&mut *tx)
        .await?;
    }
    // Rotate while the database is still fenced. A crash during rotation
    // keeps the managed schema and a subsequent recovery can repeat the rotation.
    let rotated = if new == "standalone" && old != new {
        return_to_local(&mut tx, true).await?;
        for name in super::ROLE_TOKENS {
            let path = dir.join(name);
            ensure!(path.symlink_metadata()?.is_file(), "credential");
            // Never leave an empty credential that prevents recovery after a crash.
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            file.write_all(super::secret().as_bytes())?;
            file.as_file().sync_all()?;
            file.persist(path)?;
        }
        super::operations::sync_dir(dir)?;
        Some(credentials(dir)?)
    } else {
        None
    };
    sqlx::query("UPDATE psina_state SET installation=?,mode=?,pilot=? WHERE id=1")
        .bind(site)
        .bind(new)
        .bind(q["pilot"].to_string())
        .execute(&mut *tx)
        .await?;
    smelter_db::switch_mode(&mut tx, new != "standalone").await?;
    tx.commit().await?;
    if let Some((admin, reader, access)) = rotated {
        let state = std::sync::Arc::get_mut(app).context("busy")?;
        state.admin = admin;
        state.reader = reader;
        state.access = access;
    }
    Ok(if q["op"] == "m10-commit" {
        json!({"ok":true,"phase":"committed","ready":false})
    } else {
        json!({"ok":true})
    })
}

pub(super) async fn m10_ready(pool: &sqlx::SqlitePool, installation: &str) -> Result<()> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM psina_control c JOIN psina_state s USING(id)
         WHERE s.id=1 AND s.installation=? AND s.mode='managed' AND c.ready=1 AND c.phase='applied')",
    ).bind(installation).fetch_one(pool).await?;
    ensure!(active, "PSina M10 snapshot required");
    Ok(())
}

async fn chunk(mut file: tokio::fs::File, q: &Value, until: i64) -> Result<Value> {
    let offset = q["offset"].as_u64().context("offset")?;
    let size = file.metadata().await?.len();
    ensure!(offset <= size, "offset");
    file.seek(io::SeekFrom::Start(offset)).await?;
    let mut buf = vec![0u8; (size - offset).min(8192) as usize];
    file.read_exact(&mut buf).await?;
    fresh(until)?;
    Ok(json!({"hex":hex::encode(buf),"size":size}))
}

async fn handle(app: &mut Shared, packages: &mut Packages, dir: &Path, q: &Value) -> Result<Value> {
    let op = field(q, "op")?;
    if op == "protocol" {
        return Ok(json!({"protocol":1,"format":1,"version":env!("CARGO_PKG_VERSION")}));
    }
    if matches!(op, "mode" | "m10-commit") {
        packages.clear();
        return mode(app, dir, q).await;
    }
    let pool = &app.store.pool;
    if matches!(op, "m10-inspect" | "m10-prepare" | "m10-ack" | "m10-ready") {
        return mode_control::handle(pool, q).await;
    }
    let m10 = mode_control::enabled(&mut *pool.acquire().await?).await?;
    if m10 {
        let ready: bool =
            sqlx::query_scalar("SELECT ready=1 AND phase='applied' FROM psina_control WHERE id=1")
                .fetch_one(pool)
                .await?;
        ensure!(
            ready && op != "register-worker",
            "PSina M10 snapshot required"
        );
    }
    // Opening the private pipe for protocol discovery does not enroll a server.
    let linked: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='psina_state')")
            .fetch_one(pool)
            .await?;
    let (mode, site, pilot): (String, Option<String>, String) = if linked {
        sqlx::query_as("SELECT mode,installation,pilot FROM psina_state WHERE id=1")
            .fetch_one(pool)
            .await?
    } else {
        ("standalone".into(), None, "[]".into())
    };
    if op == "shared" {
        ensure!(mode == "standalone", "managed");
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {}", field(q, "token")?).parse()?,
        );
        let role = super::role(app, &headers).map_err(|_| anyhow::anyhow!("unknown"))?;
        return Ok(json!({"role":role}));
    }
    if op == "register-worker" {
        ensure!(mode == "managed", "worker mode");
        let one = app.store.issue().await?;
        let worker = app
            .store
            .register(&one.token)
            .await?
            .context("registration")?;
        ensure!(
            app.store.agent(&worker.token).await?.as_ref() == Some(&worker.agent_id),
            "worker"
        );
        return Ok(json!({"agent_id":worker.agent_id,"token":worker.token}));
    }
    let inst = field(q, "installation")?;
    ensure!(site.as_deref().is_none_or(|x| x == inst), "site");
    if matches!(
        op,
        "m10-origin"
            | "m10-membership"
            | "m10-receipt"
            | "m10-ack-result"
            | "delivery-intent"
            | "delivery-sending"
            | "delivery-result"
            | "delivery-status"
    ) {
        return managed::handle(app, q, op, inst).await;
    }
    if op == "link" {
        let id = field(q, "local_id")?;
        let subject = field(q, "subject")?;
        let project = field(q, "project")?;
        ensure!(
            smelter_protocol::integration_profile::project_name(project),
            "unsupported project name"
        );
        ensure!(app.access.registered(project), "unknown project");
        let mut tx = pool.begin().await?;
        if !linked {
            // The first successful account link and format marker must commit together.
            sqlx::raw_sql("CREATE TABLE IF NOT EXISTS psina_state(id INTEGER PRIMARY KEY CHECK(id=1),installation TEXT,
        mode TEXT NOT NULL CHECK(mode IN ('standalone','pilot','managed')),pilot TEXT NOT NULL);
        INSERT OR IGNORE INTO psina_state VALUES(1,NULL,'standalone','[]');
        CREATE TABLE IF NOT EXISTS psina_links(installation TEXT NOT NULL, local_id TEXT PRIMARY KEY,subject TEXT UNIQUE NOT NULL,project TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS psina_jobs(request_id TEXT PRIMARY KEY,fingerprint TEXT NOT NULL,actor TEXT NOT NULL,
            pipeline_id TEXT NOT NULL UNIQUE REFERENCES pipelines(pipeline_id));").execute(&mut *tx).await?;
            smelter_db::init_psina(&mut tx).await?;
        }
        sqlx::query("UPDATE psina_state SET installation=? WHERE id=1")
            .bind(inst)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT OR IGNORE INTO psina_links VALUES (?,?,?,?)")
            .bind(inst)
            .bind(id)
            .bind(subject)
            .bind(project)
            .execute(&mut *tx)
            .await?;
        let _: String = sqlx::query_scalar(
            "SELECT subject FROM psina_links WHERE installation=? AND local_id=? AND subject=? AND project=?",
        )
        .bind(inst)
        .bind(id)
        .bind(subject)
        .bind(project)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(json!({"ok":true}));
    }
    let deadline = q["deadline"].as_i64().context("deadline")?;
    fresh(deadline)?;
    let project = field(q, "project")?;
    ensure!(
        site.as_deref() == Some(inst) && app.access.registered(project) && mode != "standalone",
        "project"
    );
    let actor = field(q, "actor")?;
    let kind = field(q, "kind")?;
    if kind != "human" {
        field(q, "decision_id")?;
    }
    match kind {
        "human" => {
            let id = field(q, "local_id")?;
            if q.get("membership").is_some() {
                managed::membership(pool, q, inst, project, id, actor).await?;
            } else {
                let _: String = sqlx::query_scalar(
                    "SELECT subject FROM psina_links WHERE installation=? AND local_id=? AND subject=? AND project=?",
                )
                .bind(inst)
                .bind(id)
                .bind(actor)
                .bind(project)
                .fetch_one(pool)
                .await?;
            }
            ensure!(
                mode == "managed"
                    || serde_json::from_str::<Vec<String>>(&pilot)?
                        .iter()
                        .any(|s| s == id),
                "pilot"
            );
        }
        "service" => ensure!(
            mode == "managed" && matches!(op, "runs" | "start"),
            "service"
        ),
        "builder" => ensure!(mode == "managed" && op == "package", "builder"),
        "publisher" => {
            ensure!(mode == "managed" && op == "package", "publisher");
            managed::publisher(pool, q, inst, project, actor).await?;
        }
        "agent" => ensure!(mode == "managed" && op == "runs", "agent"),
        _ => anyhow::bail!("kind"),
    }
    let actor = format!("psina:{kind}:{actor}");
    match op {
        "runs" => {
            let limit = q["limit"].as_i64().context("limit")?;
            let offset = q["offset"].as_i64().context("offset")?;
            ensure!((1..=100).contains(&limit) && offset >= 0, "page");
            let total: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM runs JOIN pipelines USING(pipeline_id) WHERE project=?",
            )
            .bind(project)
            .fetch_one(pool)
            .await?;
            let items=sqlx::query("SELECT run_id,attempt_id,pipeline_id,status FROM runs r JOIN pipelines USING(pipeline_id)
                WHERE project=? ORDER BY r.rowid DESC LIMIT ? OFFSET ?")
                .bind(project).bind(limit).bind(offset).fetch_all(pool).await?
                .into_iter().map(|r|json!({"run":r.get::<String,_>(0),"attempt":r.get::<Option<String>,_>(1),
                    "pipeline":r.get::<String,_>(2),"status":r.get::<String,_>(3)})).collect::<Vec<_>>();
            Ok(json!({"total":total,"items":items}))
        }
        "report" | "diagnostics" | "log" => {
            let run = uuid(q, "run")?;
            let attempt = uuid(q, "attempt")?;
            let r=sqlx::query("SELECT d.started_at,d.finished_at,r.exit_code,json_extract(g.report,'$.verdict') AS verdict,
                     json_extract(g.report,'$.result.status') AS result FROM runs r JOIN pipelines p USING(pipeline_id)
                     JOIN diagnostic_attempts d USING(run_id) LEFT JOIN game_reports g ON g.run_id=r.run_id AND g.attempt_id=r.attempt_id
                     WHERE p.project=? AND r.run_id=? AND r.attempt_id=?")
                .bind(project).bind(run).bind(attempt).fetch_one(pool).await?;
            if op == "log" {
                return chunk(
                    tokio::fs::File::open(app.store.log_path(run)).await?,
                    q,
                    deadline,
                )
                .await;
            }
            if op == "report" {
                return Ok(
                    json!({"verdict":r.try_get::<String,_>("verdict")?,"result":r.try_get::<String,_>("result")?}),
                );
            }
            Ok(
                json!({"started_at":r.try_get::<Option<i64>,_>(0)?,"finished_at":r.try_get::<Option<i64>,_>(1)?,
                "exit_code":r.try_get::<Option<i64>,_>(2)?}),
            )
        }
        "package" | "head" => {
            let channel = field(q, "channel")?;
            let row=sqlx::query("SELECT e.id,e.run_id,e.attempt_id,e.sha256,e.size,e.package FROM channel_heads h JOIN channel_events e ON h.id=e.id
                    JOIN deliverable d ON d.project=e.project AND d.run_id=e.run_id AND d.attempt_id=e.attempt_id
                     AND d.package=e.package AND d.sha256=e.sha256 AND d.size=e.size
                    WHERE h.project=? AND h.channel=? AND e.project=h.project AND e.channel=h.channel")
                .bind(project).bind(channel).fetch_one(pool).await?;
            let event: String = row.try_get(0)?;
            let run: String = row.try_get(1)?;
            let attempt: String = row.try_get(2)?;
            let sha: String = row.try_get(3)?;
            let size: i64 = row.try_get(4)?;
            if op == "head" {
                return Ok(
                    json!({"event":event,"run":run,"attempt":attempt,"sha256":sha,"size":size,"path":row.try_get::<String,_>(5)?}),
                );
            }
            ensure!(
                event == uuid(q, "event")?
                    && run == uuid(q, "run")?
                    && attempt == uuid(q, "attempt")?
                    && sha == field(q, "sha256")?,
                "stale"
            );
            ensure!(
                sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
                "hash"
            );
            let offset = q["offset"].as_u64().context("offset")?;
            let path = artifacts::directory(&app.store).join(&sha);
            let bytes = packages.read(&path, &sha, size, offset, deadline)?;
            Ok(json!({"hex":hex::encode(bytes),"size":size}))
        }
        "publish" => {
            let run = uuid(q, "run")?;
            let attempt = uuid(q, "attempt")?;
            let _: String = sqlx::query_scalar(
                "SELECT run_id FROM deliverable WHERE project=? AND run_id=? AND attempt_id=?",
            )
            .bind(project)
            .bind(run)
            .bind(attempt)
            .fetch_one(pool)
            .await?;
            let input = json!({"project":project,"channel":field(q,"channel")?,"action":"assign",
                "run_id":run,"sha256":field(q,"sha256")?,"expected_id":q["expected_id"],
                "request_id":uuid(q,"request_id")?,"confirm":q["confirm"]});
            channels::managed(app, &actor, input, deadline)
                .await
                .map_err(|_| anyhow::anyhow!("publish"))
        }
        "start" | "retry" => {
            let prior = if op == "retry" {
                Some(uuid(q, "pipeline")?)
            } else {
                None
            };
            let origin = managed::origin(pool, q, inst, project, &actor).await?;
            let mut identity = json!([inst, actor, project, op, prior, q["decision_id"]]);
            if let Some(o) = &origin {
                identity.as_array_mut().context("identity")?.push(o.clone());
            }
            let ticket = Ticket {
                id: uuid(q, "request_id")?.into(),
                fingerprint: digest(&identity.to_string()),
                actor,
                deadline,
                origin,
            };
            let pipeline = if let Some((id, fp)) = sqlx::query_as::<_, (String, String)>(
                "SELECT pipeline_id,fingerprint FROM psina_jobs WHERE request_id=?",
            )
            .bind(&ticket.id)
            .fetch_optional(pool)
            .await?
            {
                ensure!(ticket.fingerprint == fp, "conflict");
                id
            } else {
                projects::managed(app, project, prior, &ticket)
                    .await
                    .map_err(|_| anyhow::anyhow!("schedule"))?
                    .0
                    .pipeline_id
            };
            let run: String = sqlx::query_scalar(
                "SELECT run_id FROM runs WHERE pipeline_id=? AND current=1 ORDER BY name LIMIT 1",
            )
            .bind(&pipeline)
            .fetch_one(pool)
            .await?;
            Ok(json!({"pipeline":pipeline,"run":run}))
        }
        "cancel" => {
            let run = uuid(q, "run")?;
            let pipeline: String = sqlx::query_scalar(
                "SELECT pipeline_id FROM runs JOIN pipelines USING(pipeline_id)
                WHERE run_id=? AND project=? AND current=1 AND attempt_id IS ?",
            )
            .bind(run)
            .bind(project)
            .bind(q["attempt"].as_str())
            .fetch_one(pool)
            .await?;
            projects::permission(app, Role::Operator, &pipeline)
                .await
                .map_err(|_| anyhow::anyhow!("cancel"))?;
            fresh(deadline)?;
            let result = app.store.cancel(run).await?.context("run")?;
            app.changes.send_replace(());
            Ok(json!({"run":result.run_id,"status":result.status}))
        }
        _ => anyhow::bail!("operation"),
    }
}

pub(crate) async fn serve(dir: &Path) -> Result<()> {
    let _guard = super::lock_data(dir)?;
    super::operations::rotation_complete(dir)?;
    smelter_db::check_directory(dir, true).await?;
    let (admin, reader, access) = credentials(dir)?;
    let store = Store::open_psina(dir).await?;
    mode_control::restart(&store.pool).await?;
    let mut app: Shared = App {
        store,
        admin,
        reader,
        access,
        model: Default::default(),
        online: Default::default(),
        changes: tokio::sync::watch::channel(()).0,
    }
    .into();
    let mut packages = Packages::default();
    let mut workers = super::managed_worker::Host::default();
    let mut stdin = io::stdin().lock();
    loop {
        let mut line = String::new();
        let mut bounded = std::io::Read::take(&mut stdin, 32769);
        if bounded.read_line(&mut line)? == 0 {
            break;
        }
        ensure!(line.len() <= 32768 && line.ends_with('\n'), "invalid frame");
        let q: Value = serde_json::from_str(&line)?;
        let operation = q["op"].as_str().unwrap_or_default();
        if matches!(operation, "mode" | "m10-prepare" | "m10-commit") {
            workers.stop().await;
            packages.clear();
        }
        let result = if operation.starts_with("worker-") {
            workers.call(&app, dir, &q).await
        } else {
            Box::pin(handle(&mut app, &mut packages, dir, &q)).await
        }
        .and_then(|data| {
            if let Some(deadline) = q["deadline"].as_i64() {
                fresh(deadline)?;
            }
            Ok(data)
        });
        let reply = match result {
            Ok(data) => json!({"ok":true,"data":data}),
            Err(_) => json!({"ok":false}),
        };
        println!("{reply}");
        io::stdout().flush()?;
    }
    workers.stop().await;
    app.store.pool.close().await;
    Ok(())
}
