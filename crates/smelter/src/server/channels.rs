//! Delivery moves pointers to exact, trusted game attempts. The artifact
//! files and completed reports themselves are never rewritten.
use super::{Error, FORBIDDEN, Id, Role, Shared, Store, artifacts, digest};
use axum::response::IntoResponse;
use axum::{
    Extension, Json, Router,
    extract::{Query, State},
    http::{StatusCode, header},
    response::Response,
    routing::{get, post},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use tokio::fs::File;
use uuid::Uuid;
#[cfg(test)]
pub(super) mod tests;

const MISSING: Error = Error(StatusCode::NOT_FOUND, "assignment not found");
const GONE: Error = Error(StatusCode::GONE, "package no longer available");
const INVALID: Error = Error(
    StatusCode::UNPROCESSABLE_ENTITY,
    "expected a verified game package for this project",
);
const CHANGED: Error = Error(
    StatusCode::CONFLICT,
    "channel changed, refresh before confirming",
);
const REUSED: Error = Error(
    StatusCode::CONFLICT,
    "request_id reused with different parameters",
);
const CORRUPT: Error = Error(
    StatusCode::CONFLICT,
    "package unavailable or SHA-256 mismatch",
);

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/channels", get(list).post(change))
        .route("/channels/{id}", get(detail))
        .route("/channels/{id}/download", get(download))
        .route("/channels/cleanup", post(cleanup))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    project: Option<String>,
    channel: Option<String>,
    active: Option<bool>,
    before: Option<String>,
    limit: Option<u32>,
    #[serde(default)]
    snapshot: bool,
    green_before: Option<String>,
}

#[derive(Debug, Serialize)]
struct Entry {
    id: String,
    previous_id: Option<String>,
    project: String,
    channel: String,
    action: String,
    actor: String,
    request_id: Option<String>,
    run_id: String,
    attempt_id: String,
    pipeline_id: String,
    package: String,
    sha256: String,
    size: i64,
    created_at: i64,
    active: bool,
    available: bool,
}

impl Entry {
    fn read(row: SqliteRow) -> sqlx::Result<Self> {
        Ok(Self {
            id: row.try_get("id")?,
            previous_id: row.try_get("previous_id")?,
            project: row.try_get("project")?,
            channel: row.try_get("channel")?,
            action: row.try_get("action")?,
            actor: row.try_get("actor")?,
            request_id: row.try_get("request_id")?,
            run_id: row.try_get("run_id")?,
            attempt_id: row.try_get("attempt_id")?,
            pipeline_id: row.try_get("pipeline_id")?,
            package: row.try_get("package")?,
            sha256: row.try_get("sha256")?,
            size: row.try_get("size")?,
            created_at: row.try_get("created_at")?,
            active: row.try_get("active")?,
            available: row.try_get("available")?,
        })
    }

    async fn lookup(db: &mut SqliteConnection, id: &str) -> Result<Self, Error> {
        let row = sqlx::query("SELECT * FROM channel_history WHERE id=?")
            .bind(id)
            .fetch_optional(db)
            .await?
            .ok_or(MISSING)?;
        Ok(Self::read(row)?)
    }

    async fn verify(&self, store: &Store) -> Result<File, Error> {
        if !self.available {
            return Err(GONE);
        }
        let path = artifacts::directory(store).join(&self.sha256);
        artifacts::verified(&path, &self.sha256, self.size)
            .await
            .map_err(|_| CORRUPT)
    }
}

// Read one more row than requested to distinguish a final full page.
async fn page(
    db: &mut SqliteConnection,
    project: &str,
    channel: &str,
    before: Option<&str>,
    limit: u32,
    available: bool,
) -> Result<Value, Error> {
    let rows = sqlx::query(
        "SELECT * FROM channel_history WHERE project=?1 AND channel=?2
         AND seq < CASE WHEN ?3 IS NULL THEN 9223372036854775807
           ELSE (SELECT seq FROM channel_events WHERE id=?3 AND project=?1 AND channel=?2) END
         AND (NOT ?4 OR available) ORDER BY seq DESC LIMIT ?5",
    )
    .bind(project)
    .bind(channel)
    .bind(before)
    .bind(available)
    .bind(limit + 1)
    .fetch_all(db)
    .await?;
    let more = rows.len() > limit as usize;
    let entries = rows
        .into_iter()
        .take(limit as usize)
        .map(Entry::read)
        .collect::<sqlx::Result<Vec<_>>>()?;
    let next = entries.last().filter(|_| more).map(|e| &e.id);
    Ok(json!({"items":entries,"next":next}))
}

async fn snapshot(app: &Shared, q: Filter) -> Result<Json<Value>, Error> {
    let invalid = Error(
        StatusCode::BAD_REQUEST,
        "expected project and channel for snapshot",
    );
    let (Some(project), Some(channel)) = (q.project, q.channel) else {
        return Err(invalid);
    };
    if q.active.is_some() || !app.access.registered(&project) {
        return Err(invalid);
    }
    let limit = q.limit.unwrap_or(25);
    // Both cursors and all heads refer to one read snapshot, including
    // availability changes from cleanup and a concurrent QA assignment.
    let mut tx = app.store.readers.begin().await?;
    let heads=sqlx::query("SELECT * FROM channel_history WHERE id IN (SELECT id FROM channel_heads WHERE project=?) ORDER BY seq DESC")
        .bind(&project).fetch_all(&mut *tx).await?.into_iter().map(Entry::read).collect::<sqlx::Result<Vec<_>>>()?;
    let history = page(
        &mut tx,
        &project,
        &channel,
        q.before.as_deref(),
        limit,
        false,
    )
    .await?;
    let green = page(
        &mut tx,
        &project,
        "latest-green",
        q.green_before.as_deref(),
        limit,
        true,
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"heads":heads,"history":history,"green":green})))
}

async fn list(State(app): State<Shared>, Query(q): Query<Filter>) -> Result<Response, Error> {
    super::check_limit(q.limit)?;
    if q.snapshot {
        return Ok(snapshot(&app, q).await?.into_response());
    }
    if q.green_before.is_some() {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "green_before requires snapshot",
        ));
    }
    // Filter hidden projects before LIMIT, including when a project has
    // been removed from the registry since an assignment was recorded.
    let projects = app
        .access
        .project_names()
        .filter(|p| q.project.as_ref().is_none_or(|v| v == *p))
        .collect::<Vec<_>>();
    let visible = json!(projects).to_string();
    let body=app.store.export_history(move|reader|{
        sqlx::query("SELECT * FROM channel_history WHERE project IN (SELECT value FROM json_each(?1))
            AND (?2 IS NULL OR channel=?2) AND (?3 IS NULL OR active=?3)
            AND seq < CASE WHEN ?4 IS NULL THEN 9223372036854775807
              ELSE (SELECT seq FROM channel_events WHERE id=?4 AND project IN (SELECT value FROM json_each(?1))
                    AND (?2 IS NULL OR channel=?2)) END
            ORDER BY seq DESC LIMIT ?5")
          .bind(visible).bind(q.channel).bind(q.active).bind(q.before).bind(q.limit.map_or(-1,i64::from))
          .fetch(reader).map(|row|Ok(Entry::read(row?)?)).boxed()
    }).await?;
    Ok(([(header::CONTENT_TYPE, "application/json")], body).into_response())
}

async fn lookup(store: &Store, id: &str) -> Result<Entry, Error> {
    let mut db = store.pool.acquire().await?;
    Entry::lookup(&mut db, id).await
}

async fn open(app: &Shared, id: &str) -> Result<(Entry, File), Error> {
    let _guard = app.store.retention.read().await;
    let entry = lookup(&app.store, id).await?;
    if !app.access.registered(&entry.project) {
        return Err(MISSING);
    }
    let file = entry.verify(&app.store).await?;
    // The active pointer can move during hashing. Refresh its status, keeping
    // the same immutable assignment ID and open descriptor.
    Ok((lookup(&app.store, id).await?, file))
}

async fn detail(State(app): State<Shared>, Id(id): Id<String>) -> Result<Json<Entry>, Error> {
    Ok(Json(open(&app, &id).await?.0))
}

async fn download(State(app): State<Shared>, Id(id): Id<String>) -> Result<Response, Error> {
    let (entry, file) = open(&app, &id).await?;
    Ok(artifacts::stream(file, &entry.sha256, entry.size))
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Change {
    project: String,
    channel: String,
    action: String,
    run_id: Option<String>,
    sha256: Option<String>,
    target_id: Option<String>,
    expected_id: Option<String>,
    request_id: String,
    confirm: bool,
}

impl Change {
    fn source(&self) -> Result<&str, Error> {
        match (
            self.action.as_str(),
            &self.run_id,
            &self.sha256,
            &self.target_id,
        ) {
            ("assign", Some(id), Some(_), None) => Ok(id),
            ("rollback", None, None, Some(id)) => Ok(id),
            ("clear", None, None, None) => self.expected_id.as_deref().ok_or(CHANGED),
            _ => Err(INVALID),
        }
    }

    async fn replay(&self, db: &mut SqliteConnection, hash: &str) -> Result<Option<Entry>, Error> {
        let row = sqlx::query("SELECT * FROM channel_history WHERE request_id=?")
            .bind(&self.request_id)
            .fetch_optional(db)
            .await?;
        if let Some(row) = row {
            if row.try_get::<&str, _>("fingerprint")? != hash {
                return Err(REUSED);
            }
            return Ok(Some(Entry::read(row)?));
        }
        Ok(None)
    }
}

async fn change(
    State(app): State<Shared>,
    Extension(role): Extension<Role>,
    Json(cmd): Json<Change>,
) -> Result<Json<Entry>, Error> {
    let actor = match role {
        Role::Admin => "admin",
        Role::Publisher => "publisher",
        _ => return Err(FORBIDDEN),
    };
    change_as(&app, actor, cmd, None).await
}

pub(super) async fn managed(
    app: &Shared,
    actor: &str,
    data: Value,
    deadline: i64,
) -> Result<Value, Error> {
    let cmd: Change = serde_json::from_value(data).map_err(|_| INVALID)?;
    if cmd.action != "assign" {
        return Err(INVALID);
    }
    let entry = change_as(app, actor, cmd, Some(deadline)).await?.0;
    Ok(json!({"event":entry.id,"run":entry.run_id,"attempt":entry.attempt_id}))
}

async fn change_as(
    app: &Shared,
    actor: &str,
    mut cmd: Change,
    deadline: Option<i64>,
) -> Result<Json<Entry>, Error> {
    if !cmd.confirm || !app.access.registered(&cmd.project) {
        return Err(FORBIDDEN);
    }
    if !matches!(
        cmd.channel.as_str(),
        "development" | "qa" | "playtest" | "release-candidate"
    ) {
        return Err(INVALID);
    }
    cmd.request_id = Uuid::parse_str(&cmd.request_id)
        .map_err(|_| INVALID)?
        .to_string();
    let fingerprint = digest(&json!([actor, cmd]).to_string());
    let store = &app.store;
    let _guard = store.retention.read().await;
    {
        let mut db = store.pool.acquire().await?;
        if let Some(record) = cmd.replay(&mut db, &fingerprint).await? {
            return Ok(Json(record));
        }
    }
    let source = lookup(store, cmd.source()?).await.map_err(|e| {
        if e.0 == StatusCode::NOT_FOUND {
            INVALID
        } else {
            e
        }
    })?;
    if cmd.project != source.project || source.action == "clear" {
        return Err(INVALID);
    }
    if cmd.action == "assign" {
        if source.action != "auto" || Some(&source.sha256) != cmd.sha256.as_ref() {
            return Err(INVALID);
        }
    } else if cmd.channel != source.channel {
        return Err(INVALID);
    }
    // A publisher may revoke an assignment even if storage is corrupt.
    if cmd.action != "clear" {
        source.verify(store).await?;
    }
    let mut tx = store.pool.begin().await?;
    if let Some(record) = cmd.replay(&mut tx, &fingerprint).await? {
        return Ok(Json(record));
    }
    let current: Option<String> =
        sqlx::query_scalar("SELECT id FROM channel_heads WHERE project=? AND channel=?")
            .bind(&cmd.project)
            .bind(&cmd.channel)
            .fetch_optional(&mut *tx)
            .await?;
    if current != cmd.expected_id
        || (cmd.action == "rollback" && current.as_ref() == Some(&source.id))
    {
        return Err(CHANGED);
    }
    let id = Uuid::new_v4().to_string();
    // Recheck the frozen, trusted attempt within the same transaction that
    // appends the event and swaps the channel head.
    let inserted = sqlx::query(
        "INSERT INTO channel_events(id,project,channel,action,actor,request_id,fingerprint,
            pipeline_id,run_id,attempt_id,package,sha256,size)
         SELECT ?,project,?,?,?,?,?,pipeline_id,run_id,attempt_id,package,sha256,size FROM deliverable
         WHERE project=? AND run_id=? AND attempt_id=? AND sha256=? AND package=? AND size=?")
        .bind(&id).bind(&cmd.channel).bind(&cmd.action).bind(actor)
        .bind(&cmd.request_id).bind(fingerprint)
        .bind(&cmd.project).bind(source.run_id).bind(source.attempt_id)
        .bind(source.sha256).bind(source.package).bind(source.size)
        .execute(&mut *tx).await?;
    if inserted.rows_affected() != 1 {
        return Err(INVALID);
    }
    let record = Entry::lookup(&mut tx, &id).await?;
    if let Some(until) = deadline {
        super::psina::fresh(until)?;
    }
    tx.commit().await?;
    Ok(Json(record))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cleanup {
    project: String,
    confirm: bool,
}

async fn cleanup(
    State(app): State<Shared>,
    Extension(role): Extension<Role>,
    Json(cmd): Json<Cleanup>,
) -> Result<Json<Value>, Error> {
    if role != Role::Admin || !cmd.confirm || !app.access.registered(&cmd.project) {
        return Err(FORBIDDEN);
    }
    let store = &app.store;
    let _guard = store.retention.write().await;
    let mut tx = store.pool.begin().await?;
    // Keep every manual assignment (rollback history), the newest two green
    // packages, and any package pinned as an engine by another pipeline.
    let removed:Vec<String> = sqlx::query_scalar(
        "DELETE FROM artifacts WHERE rowid IN (
           SELECT a.rowid FROM artifacts a JOIN channel_events e
           ON a.run_id=e.run_id AND a.attempt_id=e.attempt_id AND a.path=e.package AND a.sha256=e.sha256
           WHERE e.project=?1 AND e.action='auto'
           AND e.id NOT IN (SELECT id FROM channel_events WHERE project=?1 AND action='auto'
                            ORDER BY seq DESC LIMIT 2)
           AND NOT EXISTS (SELECT 1 FROM channel_events m WHERE m.run_id=e.run_id AND m.action!='auto')
           AND NOT EXISTS (SELECT 1 FROM pipelines p WHERE json_extract(p.plan,'$.engine.run_id')=e.run_id)
        ) RETURNING sha256"
    ).bind(&cmd.project).fetch_all(&mut *tx).await?;
    for hash in &removed {
        sqlx::query("INSERT OR IGNORE INTO channel_gc(project,sha256) VALUES (?,?)")
            .bind(&cmd.project)
            .bind(hash)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let pending: Vec<String> = sqlx::query_scalar("SELECT sha256 FROM channel_gc WHERE project=?")
        .bind(&cmd.project)
        .fetch_all(&store.pool)
        .await?;
    let mut deleted = 0;
    for hash in pending {
        let shared: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM artifacts WHERE sha256=?)")
                .bind(&hash)
                .fetch_one(&store.pool)
                .await?;
        if !shared {
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(CORRUPT);
            }
            // Do not let an async unlink outlive the lock on client disconnect.
            match std::fs::remove_file(artifacts::directory(store).join(&hash)) {
                Ok(()) => deleted += 1,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
                Err(err) => return Err(err.into()),
            }
        }
        sqlx::query("DELETE FROM channel_gc WHERE project=? AND sha256=?")
            .bind(&cmd.project)
            .bind(hash)
            .execute(&store.pool)
            .await?;
    }
    Ok(Json(json!({"retired":removed.len(),"deleted":deleted})))
}
