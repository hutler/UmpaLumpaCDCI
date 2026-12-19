//! Read-only hints for a selected run. The mutation checks the same role and
//! both budgets again, inside the submission transaction for the counters.
use super::{
    Error, Extension, Id, Json, MISSING, Permission, Plan, Role, Shared, State, StatusCode, Value,
    digest, json, permission,
};
use smelter_protocol::Status;
use sqlx::SqliteConnection;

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
    Ok(Json(
        json!({"cancel":false,"retry":!limited,"publish":publish,"limited":limited}),
    ))
}
