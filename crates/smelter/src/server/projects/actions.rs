//! Read-only hints for a selected run. The mutation checks the same role and
//! both budgets again, inside the submission transaction for the counters.
use super::{
    Error, Extension, Id, Json, MISSING, Permission, Plan, Role, Shared, State, StatusCode, Value,
    digest, json, permission,
};
use smelter_protocol::{
    Status,
    extensions::{Identity, lock_registry},
};
use sqlx::SqliteConnection;
use std::fs::File;

// Hints only read the registry. A submission must check again and prevent
// CLI changes between reading pinned versions and committing the queue.
pub(super) async fn pins(
    app: &super::App,
    plan: &Plan,
    submitting: bool,
) -> Result<(Option<Identity>, Option<File>), Error> {
    if !plan.has_extensions() {
        return Ok((None, None));
    }
    let data = app.store.logs.parent().ok_or(super::INVALID)?.to_owned();
    let plan = plan.clone();
    tokio::task::spawn_blocking(move || {
        let guard = submitting
            .then(|| lock_registry(&data))
            .transpose()
            .map_err(|_| {
                Error(
                    StatusCode::CONFLICT,
                    "extension registry busy or unavailable",
                )
            })?;
        let missing = crate::config::unavailable_pin(&data, &plan).map_err(|_| super::INVALID)?;
        Ok((missing, guard))
    })
    .await
    .map_err(anyhow::Error::from)?
}

pub(super) async fn chain_full(
    conn: &mut SqliteConnection,
    access: &Permission,
) -> Result<bool, Error> {
    let Some(root) = &access.root else {
        return Ok(false);
    };
    // Two retries plus the initial pipeline, even for runs created before M3.
    Ok(sqlx::query_scalar(
        "SELECT count(*) >= 2 FROM submissions WHERE root=? AND pipeline_id!=root",
    )
    .bind(root)
    .fetch_one(conn)
    .await?)
}

pub(super) async fn snapshot(
    conn: &mut SqliteConnection,
    role: Role,
    access: &Permission,
    plan: &Plan,
) -> Result<(Option<String>, bool), Error> {
    if role == Role::Admin {
        return Ok((None, false));
    }
    let hash =
        digest(&serde_json::to_string(&(&access.project, plan)).map_err(anyhow::Error::from)?);
    let full = sqlx::query_scalar("SELECT count(*) >= 3 FROM submissions WHERE snapshot=?")
        .bind(&hash)
        .fetch_one(conn)
        .await?;
    Ok((Some(hash), full))
}

pub(super) async fn for_run(
    State(app): State<Shared>,
    Extension(role): Extension<Role>,
    Id(id): Id<String>,
) -> Result<Json<Value>, Error> {
    let run = app.store.get(&id).await?.ok_or(MISSING)?;
    let cancellable = matches!(run.status, Status::Queued | Status::Running);
    let basic =
        |cancel| Json(json!({"cancel":cancel,"retry":false,"publish":false,"limited":false}));
    let Some(pipeline) = run.pipeline_id else {
        return Ok(basic(cancellable && role == Role::Admin));
    };
    let allowed = match permission(&app, role, &pipeline).await {
        Ok(access) => access,
        Err(Error(StatusCode::FORBIDDEN, _)) => return Ok(basic(false)),
        Err(err) => return Err(err),
    };
    if !run.status.is_terminal() {
        return Ok(basic(cancellable));
    }
    let saved = app.store.pipeline(&pipeline).await?.ok_or(MISSING)?;
    if !saved.status.is_terminal() {
        return Ok(basic(false));
    }
    let publish = allowed.publishing || saved.plan.jobs.values().any(|job| job.publish);
    let mut conn = app.store.pool.acquire().await?;
    let limited = chain_full(&mut conn, &allowed).await?
        || snapshot(&mut conn, role, &allowed, &saved.plan).await?.1;
    drop(conn);
    if !limited && let (Some(pin), _) = pins(&app, &saved.plan, false).await? {
        return Ok(Json(json!({"cancel":false,"retry":false,"publish":publish,
            "limited":false,"unavailable_pin":pin})));
    }
    Ok(Json(
        json!({"cancel":false,"retry":!limited,"publish":publish,"limited":limited}),
    ))
}
