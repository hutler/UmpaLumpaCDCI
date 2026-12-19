//! Explicit authorization for a specific immutable QA assignment and destination set.
use super::{Error, FORBIDDEN, Role, Shared, Store};
use crate::deployment::{Catalog, Scope, Snapshot, State as TargetState, Target, fingerprint};
use axum::{
    Extension, Json, Router,
    extract::{Query, State},
    http::StatusCode,
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};
use uuid::Uuid;

#[cfg(test)]
mod tests;

const STALE: Error = Error(
    StatusCode::CONFLICT,
    "QA, targets or delivery state changed; review again",
);
const INVALID: Error = Error(
    StatusCode::UNPROCESSABLE_ENTITY,
    "invalid or unsupported delivery operation",
);
const UPGRADE: Error = Error(
    StatusCode::UNPROCESSABLE_ENTITY,
    "update the publisher or refresh Channels to use delivery protocol 2 with request_id and expected operations",
);

pub(super) async fn routes(dir: &Path, store: &Store) -> anyhow::Result<Router<Shared>> {
    let catalog = Catalog::load(dir)?;
    activate(store, &catalog, "catalog_changed").await?;
    Ok(Router::new()
        .route("/deployments", get(list).post(change))
        .route("/extensions", get(super::projects::overview))
        .route("/deployments/history", get(history))
        .layer(Extension(catalog)))
}

pub(super) async fn restore(store: &Store) -> anyhow::Result<()> {
    activate(store, &Catalog::default(), "backup_restored").await
}

fn targets<'a>(c: &'a Catalog, project: &str) -> Vec<&'a Target> {
    c.targets.iter().filter(|t| t.project == project).collect()
}

// A revision belongs to one continuous activation, not just to the bytes of a
// file. Otherwise an old, never submitted approval on an idle target could be
// accepted after A -> B -> A. Preserve the revision only across normal restarts.
async fn activate(store: &Store, c: &Catalog, reason: &str) -> anyhow::Result<()> {
    let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query("DELETE FROM deployment_heartbeats")
        .execute(&mut *tx)
        .await?;
    let rows = sqlx::query(
        "SELECT seq,project,revision,status FROM deployment_log
         WHERE (status='queued' OR (status='pending' AND phase='preparing'))
           AND seq IN (SELECT max(seq) FROM deployment_events GROUP BY project,target)",
    )
    .fetch_all(&mut *tx)
    .await?;

    let mut revisions = BTreeMap::new();
    for target in &c.targets {
        let project = &target.project;
        if revisions.contains_key(project.as_str()) {
            continue;
        }
        let signature = fingerprint(&targets(c, project))?;
        let prior: Option<(String, String)> =
            sqlx::query_as("SELECT signature,revision FROM deployment_catalogs WHERE project=?")
                .bind(project)
                .fetch_optional(&mut *tx)
                .await?;
        let revision = match prior {
            Some((previous, revision)) if previous == signature => revision,
            // A 1.0.5 database may contain an active queue but no generation.
            None if rows.iter().any(|r| {
                r.get::<&str, _>("project") == project
                    && r.get::<&str, _>("status") == "queued"
                    && r.get::<&str, _>("revision") == signature
            }) =>
            {
                signature.clone()
            }
            _ => fingerprint(&(&signature, Uuid::new_v4().to_string()))?,
        };
        revisions.insert(project.as_str(), (signature, revision));
    }
    sqlx::query("DELETE FROM deployment_catalogs")
        .execute(&mut *tx)
        .await?;
    for (project, (signature, revision)) in &revisions {
        sqlx::query("INSERT INTO deployment_catalogs(project,signature,revision) VALUES(?,?,?)")
            .bind(project)
            .bind(signature)
            .bind(revision)
            .execute(&mut *tx)
            .await?;
    }

    for row in rows {
        let project: &str = row.get("project");
        if revisions
            .get(project)
            .is_some_and(|(_, r)| r == row.get::<&str, _>("revision"))
        {
            continue;
        }
        // Never start an old preparation with a newly read revision. Keep a
        // stop for reconciliation: a legacy receipt might exist locally.
        let (status, phase) = if row.get::<&str, _>("status") == "pending" {
            ("pending", Some("uncertain"))
        } else {
            ("expired", None)
        };
        let seq = sqlx::query(
            "INSERT INTO deployment_events(
                 project,target,assignment,fingerprint,revision,operation,actor,status)
             SELECT project,target,assignment,fingerprint,revision,operation,'server',?
             FROM deployment_events WHERE seq=?",
        )
        .bind(status)
        .bind(row.get::<i64, _>("seq"))
        .execute(&mut *tx)
        .await?
        .last_insert_rowid();
        sqlx::query("INSERT INTO deployment_detail(seq,phase,reason) VALUES(?,?,?)")
            .bind(seq)
            .bind(phase)
            .bind(reason)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}
#[derive(Deserialize)]
struct Filter {
    project: String,
}

fn bound_profile(target: &Target, extension: Option<&str>) -> anyhow::Result<Target> {
    match extension {
        Some(value) => target.historical(serde_json::from_str(value)?),
        None if target.extension.is_none() => Ok(target.clone()),
        None => anyhow::bail!("missing extension binding"),
    }
}

// A different project, a new target name, or a switch to Folder cannot
// bypass a pending operation. Older Folder events used the scope as their fingerprint.
async fn bind(db: &mut SqliteConnection, target: &Target, operation: &str) -> Result<(), Error> {
    let scope = match target.scope().ok_or(INVALID)? {
        Scope::Steam { app_id, branch } => format!("steam/{app_id}/{branch}"),
        Scope::Folder(hash) => hash.to_owned(),
    };
    let conflict = sqlx::query(
        "SELECT 1 FROM (
            SELECT operation FROM deployment_bindings WHERE scope=?1
            UNION ALL
            SELECT operation FROM deployment_events e WHERE status='pending' AND fingerprint=?1
              AND NOT EXISTS(SELECT 1 FROM deployment_bindings WHERE operation=e.operation)
         ) b WHERE (SELECT status FROM deployment_events WHERE operation=b.operation
                    ORDER BY seq DESC LIMIT 1)='pending' LIMIT 1",
    )
    .bind(&scope)
    .fetch_optional(&mut *db)
    .await?;
    if conflict.is_some() {
        return Err(STALE);
    }
    sqlx::query("INSERT INTO deployment_bindings(operation,scope,extension) VALUES(?,?,?)")
        .bind(operation)
        .bind(&scope)
        .bind(target.extension.as_ref().map(|ext| json!(ext).to_string()))
        .execute(db)
        .await?;
    Ok(())
}

async fn snapshot(
    db: &mut SqliteConnection,
    c: &Catalog,
    project: &str,
) -> Result<Snapshot, Error> {
    let head = sqlx::query(
        "SELECT id,sha256,action FROM channel_history
         WHERE project=? AND channel='qa' AND active=1 AND available=1
           AND actor IN ('publisher','admin') AND action IN ('assign','rollback')",
    )
    .bind(project)
    .fetch_optional(&mut *db)
    .await?;
    let assignment = head.as_ref().map(|r| r.get::<String, _>("id"));
    let targets = targets(c, project);
    let signature = fingerprint(&targets)?;
    let revision = if targets.is_empty() {
        signature
    } else {
        sqlx::query_scalar(
            "SELECT revision FROM deployment_catalogs WHERE project=? AND signature=?",
        )
        .bind(project)
        .bind(signature)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(STALE)?
    };
    let mut states = Vec::new();
    for target in targets {
        // An unresolved operation on an older assignment must also stop the worker.
        let row = sqlx::query(
            "SELECT d.*,h.last_seen,b.extension FROM deployment_log d
             LEFT JOIN deployment_bindings b USING(operation)
             LEFT JOIN deployment_heartbeats h USING(operation)
             WHERE d.project=? AND d.target=? ORDER BY d.seq DESC LIMIT 1",
        )
        .bind(project)
        .bind(&target.id)
        .fetch_optional(&mut *db)
        .await?;
        let mut state = TargetState {
            target: target.clone(),
            run_id: None,
            attempt_id: None,
            assignment: None,
            operation: None,
            remote_id: None,
            status: "idle".into(),
            created_at: None,
            reason: None,
            phase: None,
            last_seen: None,
        };
        if let Some(row) = row {
            let id: String = row.get("assignment");
            let status: &str = row.get("status");
            let same = bound_profile(target, row.get("extension"))
                .is_ok_and(|bound| row.get::<&str, _>("fingerprint") == bound.fingerprint);
            if status == "pending" || Some(&id) == assignment.as_ref() {
                state.assignment = Some(id);
                state.run_id = Some(row.get("run_id"));
                state.attempt_id = Some(row.get("attempt_id"));
                state.operation = Some(row.get("operation"));
                state.remote_id = row.get("remote_id");
                state.phase = row.get("phase");
                state.reason = row.get("reason");
                state.created_at = Some(row.get("created_at"));
                state.last_seen = row.get("last_seen");
                state.status = if !same {
                    "configuration_changed"
                } else if status == "queued" && row.get::<&str, _>("revision") != revision {
                    "expired"
                } else {
                    status
                }
                .into();
            }
        }
        states.push(state);
    }
    Ok(Snapshot {
        delivery_version: 2,
        revision,
        assignment,
        sha256: head.as_ref().map(|r| r.get("sha256")),
        action: head.map(|r| r.get("action")),
        targets: states,
    })
}
async fn list(
    State(app): State<Shared>,
    Extension(c): Extension<Catalog>,
    Query(f): Query<Filter>,
) -> Result<Json<Snapshot>, Error> {
    let mut tx = app.store.readers.begin().await?;
    Ok(Json(snapshot(&mut tx, &c, &f.project).await?))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct History {
    project: String,
    target: Option<String>,
    assignment: Option<String>,
    operation: Option<String>,
    before: Option<i64>,
    limit: Option<u32>,
}

fn event(r: SqliteRow) -> Value {
    let mut event = json!({
        "seq":r.get::<i64,_>("seq"),
        "target":r.get::<String,_>("target"),"assignment":r.get::<String,_>("assignment"),
        "operation":r.get::<String,_>("operation"),"status":r.get::<String,_>("status"),
        "remote_id":r.get::<Option<String>,_>("remote_id"), "actor":r.get::<String,_>("actor"),
        "created_at":r.get::<i64,_>("created_at"), "sha256":r.get::<String,_>("sha256"),
        "run_id":r.get::<String,_>("run_id"),"attempt_id":r.get::<String,_>("attempt_id"),
        "revision":r.get::<String,_>("revision"),"fingerprint":r.get::<String,_>("fingerprint"),
        "reason":r.get::<Option<String>,_>("reason"),"phase":r.get::<Option<String>,_>("phase")
    });
    if let Some(ext) = r.get::<Option<&str>, _>("extension") {
        event["extension"] = serde_json::from_str::<crate::deployment::External>(ext)
            .map_or(Value::Null, |e| json!(e));
    }
    event
}

async fn history(
    State(app): State<Shared>,
    Query(f): Query<History>,
) -> Result<Json<Value>, Error> {
    let limit = f.limit.unwrap_or(100);
    if !(1..=100).contains(&limit) || f.before.is_some_and(|seq| seq <= 0) {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "expected positive cursor and limit 1..100",
        ));
    }
    let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT * FROM deployment_log LEFT JOIN deployment_bindings USING(operation) WHERE projection=0 AND project=",
    );
    query.push_bind(&f.project);
    if let Some(target) = &f.target {
        query.push(" AND target=").push_bind(target);
    }
    if let Some(id) = &f.assignment {
        query.push(" AND assignment=").push_bind(id);
    }
    if let Some(id) = &f.operation {
        query.push(" AND operation=").push_bind(id);
    }
    if let Some(before) = f.before {
        query.push(" AND seq<").push_bind(before);
    }
    query.push(" ORDER BY seq DESC LIMIT ").push_bind(limit + 1);
    let rows = query.build().fetch_all(&app.store.readers).await?;
    let more = rows.len() > limit as usize;
    let items = rows
        .into_iter()
        .take(limit as usize)
        .map(event)
        .collect::<Vec<_>>();
    if f.limit.is_none() && f.before.is_none() {
        // Original CLI expects a bare array.
        return Ok(Json(Value::Array(items)));
    }
    let next = items.last().filter(|_| more).map(|row| &row["seq"]);
    Ok(Json(json!({"items":items,"next":next})))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    project: String,
    action: String,
    assignment: String,
    revision: String,
    #[serde(default)]
    confirm: bool,
    sha256: Option<String>,
    targets: Vec<String>,
    operation: Option<String>,
    status: Option<String>,
    remote_id: Option<String>,
    request_id: Option<String>,
    expected: Option<BTreeMap<String, Option<String>>>,
    delivery_version: Option<u8>,
    reason: Option<String>,
    fingerprint: Option<String>,
}

struct Transition<'a> {
    status: &'a str,
    phase: Option<&'static str>,
    reason: Option<&'a str>,
}

impl<'a> Transition<'a> {
    fn simple(status: &'a str) -> Self {
        Self {
            status,
            phase: None,
            reason: None,
        }
    }

    fn pending(phase: &'static str) -> Self {
        Self {
            status: "pending",
            phase: Some(phase),
            reason: None,
        }
    }
}

// Never store provider output, arbitrary machine paths or raw error text.
fn report<'a>(cmd: &'a Command, state: &TargetState) -> Result<Transition<'a>, Error> {
    let status = cmd.status.as_deref().ok_or(INVALID)?;
    let reason = cmd.reason.as_deref();
    if let Some(remote) = cmd.remote_id.as_deref() {
        if let Some(extension) = &state.target.extension
            && (!extension.accepts_receipt(remote, cmd.operation.as_deref())
                || !matches!(
                    (status, state.phase.as_deref()),
                    ("uploaded", Some("sending")) | ("reconciled", Some("sending" | "uncertain"))
                ))
        {
            return Err(INVALID);
        }
        if reason.is_some()
            || !state
                .target
                .provider
                .accepts(status, remote, &cmd.assignment)
        {
            return Err(INVALID);
        }
        // Already-known Steam results and matching existing files need no new effect.
        return Ok(Transition::simple(status));
    }
    let phase = match (status, reason) {
        (
            "pending",
            Some("transport_unknown" | "receipt_unknown" | "steam_pending" | "folder_conflict"),
        ) => Some("uncertain"),
        (
            "failed",
            Some(
                "preparation_failed"
                | "package_unavailable"
                | "folder_unavailable"
                | "steam_configuration",
            ),
        ) if state.phase.as_deref() == Some("preparing") => Some("preparing"),
        ("failed", Some("not_published")) => Some("reconciled"),
        _ => return Err(INVALID),
    };
    Ok(Transition {
        status,
        phase,
        reason,
    })
}

async fn heartbeat(db: &mut SqliteConnection, operation: &str) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO deployment_heartbeats(operation,last_seen)
                 VALUES(?,CAST(unixepoch('subsec')*1000 AS INTEGER))
                 ON CONFLICT(operation) DO UPDATE SET last_seen=excluded.last_seen",
    )
    .bind(operation)
    .execute(db)
    .await?;
    Ok(())
}

async fn append(
    db: &mut SqliteConnection,
    cmd: &Command,
    actor: &str,
    target: &Target,
    operation: &str,
    event: &Transition<'_>,
) -> Result<(), Error> {
    let seq = sqlx::query(
        "INSERT INTO deployment_events(
            project,target,assignment,fingerprint,revision,operation,actor,status,remote_id)
         VALUES(?,?,?,?,?,?,?,?,?)",
    )
    .bind(&cmd.project)
    .bind(&target.id)
    .bind(&cmd.assignment)
    .bind(&target.fingerprint)
    .bind(&cmd.revision)
    .bind(operation)
    .bind(actor)
    .bind(event.status)
    .bind(&cmd.remote_id)
    .execute(&mut *db)
    .await?
    .last_insert_rowid();
    if event.phase.is_some() || event.reason.is_some() {
        sqlx::query("INSERT INTO deployment_detail(seq,phase,reason) VALUES(?,?,?)")
            .bind(seq)
            .bind(event.phase)
            .bind(event.reason)
            .execute(&mut *db)
            .await?;
    }
    if event.status == "pending" && event.phase != Some("uncertain") {
        heartbeat(db, operation).await?;
    } else if event.status != "queued" {
        sqlx::query("DELETE FROM deployment_heartbeats WHERE operation=?")
            .bind(operation)
            .execute(&mut *db)
            .await?;
    }
    Ok(())
}

// The current target may now refer to another assignment (or no QA at all).
// Validate the historical operation itself, including its original destination.
async fn verify(
    db: &mut SqliteConnection,
    cmd: &Command,
    actor: &str,
    target: &Target,
    operation: &str,
) -> Result<(), Error> {
    let row = sqlx::query(
        "SELECT status,remote_id FROM deployment_events
         WHERE operation=? AND assignment=? AND project=? AND target=? AND fingerprint=?
         ORDER BY seq DESC LIMIT 1",
    )
    .bind(operation)
    .bind(&cmd.assignment)
    .bind(&cmd.project)
    .bind(&target.id)
    .bind(&target.fingerprint)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(STALE)?;
    if cmd.remote_id.is_none()
        || cmd.remote_id != row.get::<Option<String>, _>("remote_id")
        || cmd.fingerprint.as_ref() != Some(&target.fingerprint)
    {
        return Err(STALE);
    }
    match row.get::<&str, _>("status") {
        "verified" => return Ok(()),
        "uploaded" | "restored" | "reconciled" => {}
        _ => return Err(STALE),
    }
    let head = sqlx::query(
        "SELECT seq,operation FROM deployment_events
         WHERE project=? AND target=? ORDER BY seq DESC LIMIT 1",
    )
    .bind(&cmd.project)
    .bind(&target.id)
    .fetch_one(&mut *db)
    .await?;
    append(
        db,
        cmd,
        actor,
        target,
        operation,
        &Transition::simple("verified"),
    )
    .await?;
    if head.get::<&str, _>("operation") != operation {
        // 1.0.5 reads the last physical row. Preserve that head on downgrade,
        // but do not expose this projection as a new event in paginated history.
        let old_seq = head.get::<i64, _>("seq");
        let seq = sqlx::query(
            "INSERT INTO deployment_events(
               project,target,assignment,fingerprint,revision,operation,actor,status,remote_id,created_at)
             SELECT project,target,assignment,fingerprint,revision,operation,actor,status,remote_id,created_at
             FROM deployment_events WHERE seq=?",
        )
        .bind(old_seq)
        .execute(&mut *db)
        .await?
        .last_insert_rowid();
        sqlx::query(
            "INSERT INTO deployment_detail(seq,phase,reason,projection)
                     SELECT ?,phase,reason,1 FROM deployment_log WHERE seq=?",
        )
        .bind(seq)
        .bind(old_seq)
        .execute(&mut *db)
        .await?;
    }
    Ok(())
}

async fn change(
    State(app): State<Shared>,
    Extension(role): Extension<Role>,
    Extension(c): Extension<Catalog>,
    Json(cmd): Json<Command>,
) -> Result<Json<Value>, Error> {
    let actor = match role {
        Role::Publisher => "publisher",
        Role::Admin => "admin",
        _ => return Err(FORBIDDEN),
    };
    if !app.access.registered(&cmd.project) || !cmd.confirm {
        return Err(FORBIDDEN);
    }
    let approve = cmd.action == "approve";
    if cmd.targets.is_empty() || cmd.targets.len() > 64 || (!approve && cmd.targets.len() != 1) {
        return Err(INVALID);
    }
    if cmd.action == "claim" && cmd.delivery_version != Some(2) {
        return Err(UPGRADE);
    }
    if !matches!(cmd.action.as_str(), "report" | "verify") && cmd.remote_id.is_some() {
        return Err(INVALID);
    }
    let mut tx = app.store.pool.begin_with("BEGIN IMMEDIATE").await?;
    let request = if approve {
        let request_id = Uuid::parse_str(cmd.request_id.as_deref().ok_or(UPGRADE)?)
            .map_err(|_| UPGRADE)?
            .to_string();
        let expected = cmd.expected.as_ref().ok_or(UPGRADE)?;
        if expected.len() != cmd.targets.len()
            || cmd.targets.iter().any(|id| !expected.contains_key(id))
        {
            return Err(INVALID);
        }
        let hash = fingerprint(&(actor, &cmd))?;
        if let Some(row) =
            sqlx::query("SELECT fingerprint,response FROM deployment_approvals WHERE request_id=?")
                .bind(&request_id)
                .fetch_optional(&mut *tx)
                .await?
        {
            if row.get::<&str, _>("fingerprint") != hash {
                return Err(STALE);
            }
            return Ok(Json(
                serde_json::from_str(row.get("response")).map_err(anyhow::Error::from)?,
            ));
        }
        Some((request_id, hash))
    } else {
        None
    };
    let current = snapshot(&mut tx, &c, &cmd.project).await?;
    if current.revision != cmd.revision {
        return Err(STALE);
    }
    let mut seen = HashSet::new();
    let mut results = vec![];
    for id in &cmd.targets {
        if !seen.insert(id) {
            return Err(INVALID);
        }
        let state = current
            .targets
            .iter()
            .find(|s| &s.target.id == id)
            .ok_or(STALE)?;
        let current_assignment = current.assignment.as_ref() == Some(&cmd.assignment);
        let same = state.assignment.as_ref() == Some(&cmd.assignment)
            && state.operation.is_some()
            && state.operation == cmd.operation;
        let pending = same && state.status == "pending";
        let preparing = pending && state.phase.as_deref() == Some("preparing");
        let mut operation = cmd.operation.clone().unwrap_or_default();
        let mut profile = state.target.clone();
        if !approve && profile.extension.is_some() {
            // Verification and reconciliation follow the immutable approved pin,
            // even if the administrator has since activated a new version.
            let binding =
                sqlx::query("SELECT extension FROM deployment_bindings WHERE operation=?")
                    .bind(&operation)
                    .fetch_optional(&mut *tx)
                    .await?
                    .ok_or(STALE)?;
            profile = bound_profile(&profile, binding.get("extension")).map_err(|_| STALE)?;
            if cmd.fingerprint.as_ref() != Some(&profile.fingerprint)
                || (!matches!(cmd.action.as_str(), "report" | "verify") && profile != state.target)
            {
                return Err(STALE);
            }
        }
        let event = match cmd.action.as_str() {
            "approve" => {
                let expected = cmd.expected.as_ref().and_then(|entries| entries.get(id));
                if !current_assignment
                    || current.sha256 != cmd.sha256
                    || expected != Some(&state.operation)
                    || !matches!(state.status.as_str(), "idle" | "failed" | "expired")
                {
                    return Err(STALE);
                }
                if current.action.as_deref() == Some("rollback") && !state.target.rollback {
                    return Err(INVALID);
                }
                operation = Uuid::new_v4().to_string();
                bind(&mut tx, &profile, &operation).await?;
                Transition::simple("queued")
            }
            "claim" if current_assignment && same && state.status == "queued" => {
                Transition::pending("preparing")
            }
            "start_effect" if current_assignment && preparing => Transition::pending("sending"),
            "heartbeat"
                if pending && matches!(state.phase.as_deref(), Some("preparing" | "sending")) =>
            {
                heartbeat(&mut tx, &operation).await?;
                Transition::simple("pending")
            }
            "report" if pending => report(&cmd, state)?,
            "verify" => {
                verify(&mut tx, &cmd, actor, &profile, &operation).await?;
                Transition::simple("verified")
            }
            _ => return Err(STALE),
        };
        if !matches!(cmd.action.as_str(), "heartbeat" | "verify") {
            append(&mut tx, &cmd, actor, &profile, &operation, &event).await?;
        }
        results.push(json!({"target":id,"operation":operation,"status":event.status}));
    }
    let response = json!({"results":results});
    if let Some((id, hash)) = request {
        sqlx::query(
            "INSERT INTO deployment_approvals(request_id,fingerprint,response) VALUES(?,?,?)",
        )
        .bind(id)
        .bind(hash)
        .bind(response.to_string())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Json(response))
}
