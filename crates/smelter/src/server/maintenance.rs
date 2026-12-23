//! Drain is a persistent scheduling exclusion, not a request to kill the process.
//! The same single SQLite writer serializes this change and Store::assign.
use super::{Error, Id, Json, Router, Shared, State, StatusCode, get, post};
use serde::Serialize;

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/agents/{id}", get(status))
        .route("/agents/{id}/drain", post(drain))
        .route("/agents/{id}/resume", post(resume))
}

#[derive(Serialize)]
struct StateReport {
    id: String,
    online: bool,
    last_seen_ms: Option<i64>,
    revoked: bool,
    draining: bool,
    ready_to_stop: bool,
    run_id: Option<String>,
    attempt_id: Option<String>,
}

type Report = Result<Json<StateReport>, Error>;

async fn status(State(app): State<Shared>, Id(id): Id<String>) -> Report {
    inspect(app, id, None).await
}

async fn drain(State(app): State<Shared>, Id(id): Id<String>) -> Report {
    inspect(app, id, Some(true)).await
}

async fn resume(State(app): State<Shared>, Id(id): Id<String>) -> Report {
    inspect(app, id, Some(false)).await
}

async fn inspect(app: Shared, id: String, change: Option<bool>) -> Report {
    let mut tx = app.store.pool.begin().await?;
    let (revoked, draining, saved) = sqlx::query_as::<_, (bool, bool, Option<i64>)>(
        "SELECT digest LIKE 'revoked:%', EXISTS (SELECT 1 FROM agent_drain WHERE agent_id=agents.id),
                last_seen_ms
         FROM agents LEFT JOIN agent_contacts c ON c.agent_id=agents.id WHERE id=?",
    )
    .bind(&id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error(StatusCode::NOT_FOUND, "unknown agent"))?;
    if let Some(requested) = change {
        if revoked {
            return Err(Error(StatusCode::CONFLICT, "registration revoked"));
        }
        let query = if requested {
            "INSERT OR IGNORE INTO agent_drain(agent_id) VALUES (?)"
        } else {
            "DELETE FROM agent_drain WHERE agent_id=?"
        };
        sqlx::query(query).bind(&id).execute(&mut *tx).await?;
    }
    let busy = sqlx::query_as::<_, (String, String)>(
        "SELECT run_id,attempt_id FROM runs WHERE agent_id=? AND status IN ('running','cancelling')",
    )
    .bind(&id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    if change.is_some() {
        app.changes.send_replace(());
    }
    let online = app.online.lock().await.contains(&id);
    let draining = change.unwrap_or(draining);
    let (run_id, attempt_id) = busy.unzip();
    Ok(Json(StateReport {
        last_seen_ms: app.store.last_contact(&id, saved),
        id,
        online,
        revoked,
        draining,
        ready_to_stop: online && draining && attempt_id.is_none(),
        run_id,
        attempt_id,
    }))
}
