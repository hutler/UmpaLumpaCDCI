//! Explicit authorization for a specific immutable QA assignment and destination set.
use super::{Error, FORBIDDEN, Role, Shared};
use crate::deployment::{Catalog, Snapshot, State as TargetState, fingerprint};
use axum::{
    Extension, Json, Router,
    extract::{Query, State},
    http::StatusCode,
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::path::Path;
use uuid::Uuid;

const STALE: Error = Error(
    StatusCode::CONFLICT,
    "QA, targets or delivery state changed; review again",
);
const INVALID: Error = Error(
    StatusCode::UNPROCESSABLE_ENTITY,
    "invalid or unsupported delivery operation",
);

pub(super) fn routes(dir: &Path) -> anyhow::Result<Router<Shared>> {
    let file = dir.join("destinations.json");
    let catalog = if file.try_exists()? {
        let c: Catalog = serde_json::from_slice(&std::fs::read(file)?)?;
        c.validate()?;
        c
    } else {
        Catalog::default()
    };
    Ok(Router::new()
        .route("/deployments", get(list).post(change))
        .route("/deployments/history", get(history))
        .layer(Extension(catalog)))
}

#[derive(Deserialize)]
struct Filter {
    project: String,
}

async fn snapshot(
    db: &mut SqliteConnection,
    c: &Catalog,
    project: &str,
) -> Result<Snapshot, Error> {
    let head=sqlx::query("SELECT id,sha256,action FROM channel_history WHERE project=? AND channel='qa' AND active=1 AND available=1 AND actor IN ('publisher','admin') AND action IN ('assign','rollback')")
        .bind(project).fetch_optional(&mut *db).await?;
    let assignment = head.as_ref().map(|r| r.get::<String, _>("id"));
    let targets: Vec<_> = c.targets.iter().filter(|t| t.project == project).collect();
    let revision = fingerprint(&targets)?;
    let mut states = Vec::new();
    for target in targets {
        // An unresolved operation on an older assignment must also stop the worker.
        let row=sqlx::query("SELECT d.*,e.run_id,e.attempt_id FROM deployment_events d JOIN channel_events e ON d.assignment=e.id WHERE d.project=? AND d.target=? ORDER BY d.seq DESC LIMIT 1")
            .bind(project).bind(&target.id).fetch_optional(&mut *db).await?;
        let mut state = TargetState {
            target: target.clone(),
            run_id: None,
            attempt_id: None,
            assignment: None,
            operation: None,
            remote_id: None,
            status: "idle".into(),
        };
        if let Some(row) = row {
            let id: String = row.get("assignment");
            let status: &str = row.get("status");
            let same = row.get::<&str, _>("fingerprint") == target.fingerprint;
            if status == "pending" || Some(&id) == assignment.as_ref() {
                state.assignment = Some(id);
                state.run_id = Some(row.get("run_id"));
                state.attempt_id = Some(row.get("attempt_id"));
                state.operation = Some(row.get("operation"));
                state.remote_id = row.get("remote_id");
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
async fn history(State(app): State<Shared>, Query(f): Query<Filter>) -> Result<Json<Value>, Error> {
    let rows=sqlx::query("SELECT d.*,c.sha256,c.run_id,c.attempt_id FROM deployment_events d JOIN channel_events c ON d.assignment=c.id WHERE d.project=? ORDER BY d.seq DESC LIMIT 100")
        .bind(f.project).fetch_all(&app.store.readers).await?;
    Ok(Json(Value::Array(rows.into_iter().map(|r|json!({
        "target":r.get::<String,_>("target"),"assignment":r.get::<String,_>("assignment"),
        "operation":r.get::<String,_>("operation"),"status":r.get::<String,_>("status"),
        "remote_id":r.get::<Option<String>,_>("remote_id"), "actor":r.get::<String,_>("actor"),
        "created_at":r.get::<i64,_>("created_at"), "sha256":r.get::<String,_>("sha256"),
        "run_id":r.get::<String,_>("run_id"),"attempt_id":r.get::<String,_>("attempt_id"),
        "revision":r.get::<String,_>("revision"),"fingerprint":r.get::<String,_>("fingerprint")
    })).collect())))
}

#[derive(Deserialize)]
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
    let mut tx = app.store.pool.begin_with("BEGIN IMMEDIATE").await?;
    let current = snapshot(&mut tx, &c, &cmd.project).await?;
    if current.revision != cmd.revision {
        return Err(STALE);
    }
    let mut seen = std::collections::HashSet::new();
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
        let mut operation = state.operation.clone().unwrap_or_default();
        let status = match cmd.action.as_str() {
            "approve" => {
                if !current_assignment
                    || current.sha256 != cmd.sha256
                    || !matches!(state.status.as_str(), "idle" | "failed" | "expired")
                {
                    return Err(STALE);
                }
                if current.action.as_deref() == Some("rollback") && !state.target.rollback {
                    return Err(INVALID);
                }
                operation = Uuid::new_v4().to_string();
                "queued"
            }
            "claim" if current_assignment && same && state.status == "queued" => "pending",
            "report" if same && state.status == "pending" => {
                let status = cmd.status.as_deref().ok_or(INVALID)?;
                if status == "failed" {
                    if cmd.remote_id.is_some() {
                        return Err(INVALID);
                    }
                } else {
                    let remote = cmd.remote_id.as_deref().ok_or(INVALID)?;
                    if !state
                        .target
                        .provider
                        .accepts(status, remote, &cmd.assignment)
                    {
                        return Err(INVALID);
                    }
                }
                status
            }
            "verify"
                if same
                    && matches!(
                        state.status.as_str(),
                        "uploaded" | "restored" | "reconciled"
                    )
                    && state.remote_id == cmd.remote_id =>
            {
                "verified"
            }
            _ => return Err(STALE),
        };
        if !matches!(cmd.action.as_str(), "report" | "verify") && cmd.remote_id.is_some() {
            return Err(INVALID);
        }
        sqlx::query("INSERT INTO deployment_events(project,target,assignment,fingerprint,revision,operation,actor,status,remote_id) VALUES(?,?,?,?,?,?,?,?,?)")
          .bind(&cmd.project).bind(id).bind(&cmd.assignment).bind(&state.target.fingerprint).bind(&cmd.revision)
          .bind(&operation).bind(actor).bind(status).bind(&cmd.remote_id).execute(&mut *tx).await?;
        results.push(json!({"target":id,"operation":operation,"status":status}));
    }
    tx.commit().await?;
    Ok(Json(json!({"results":results})))
}
