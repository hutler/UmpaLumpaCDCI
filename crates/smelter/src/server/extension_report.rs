//! Optional, read-only analysis of a completed attempt. No channel, gate or
//! deployment code consumes this output. No extension HTML or text in replies.
use super::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use smelter_protocol::extensions as ext;

const LIMIT: u64 = 16 * 1024;
static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Attempt {
    attempt_id: String,
}

pub(super) async fn get(
    State(app): State<Shared>,
    Id(id): Id<String>,
    Query(q): Query<Attempt>,
) -> Result<Json<Value>, Error> {
    let _guard = SLOTS
        .try_acquire()
        .map_err(|_| Error(StatusCode::TOO_MANY_REQUESTS, "report capacity exceeded"))?;
    let store = &app.store;
    let row: Option<(String, String, String)> = sqlx::query_as(
        "SELECT p.plan,r.name,r.job_id FROM runs r JOIN pipelines p USING(pipeline_id)
 WHERE r.run_id=? AND r.attempt_id=? AND r.status='succeeded'",
    )
    .bind(&id)
    .bind(&q.attempt_id)
    .fetch_optional(&store.pool)
    .await?;
    let (raw, name, job_id) = row.ok_or(Error(
        StatusCode::CONFLICT,
        "report attempt stale or incomplete",
    ))?;
    let plan: Plan = serde_json::from_str(&raw).context("invalid stored plan")?;
    let spec = plan
        .jobs
        .get(&name)
        .and_then(|job| {
            job.report
                .as_ref()
                .filter(|s| job.artifacts.contains(&s.artifact))
        })
        .ok_or(MISSING)?;
    let unavailable = || Error(StatusCode::CONFLICT, "pinned report extension unavailable");
    let pin = spec
        .pin
        .as_ref()
        .filter(|p| {
            p.id == spec.extension
                && p.kind == "report"
                && plan.extension_wire == Some(smelter_protocol::EXTENSION_WIRE)
        })
        .ok_or_else(unavailable)?;
    let data = store.logs.parent().ok_or_else(unavailable)?;
    ext::check(data, pin, "parse").map_err(|_| unavailable())?;
    let (hash, size): (String, i64) = sqlx::query_as(
        "SELECT sha256,size FROM artifacts WHERE run_id=? AND attempt_id=? AND job_id=? AND path=?",
    )
    .bind(&id)
    .bind(&q.attempt_id)
    .bind(job_id)
    .bind(&spec.artifact)
    .fetch_optional(&store.pool)
    .await?
    .ok_or(Error(StatusCode::NOT_FOUND, "report artifact missing"))?;
    if !(1..=LIMIT as i64).contains(&size) {
        return Err(Error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "report must be 1..16384 bytes",
        ));
    }
    let corrupt = || {
        Error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "report integrity check failed",
        )
    };
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(corrupt());
    }
    let file = File::open(artifacts::directory(store).join(&hash))
        .await
        .map_err(|_| corrupt())?;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| corrupt())?;
    if bytes.len() != size as usize || format!("{:x}", Sha256::digest(&bytes)) != hash {
        return Err(corrupt());
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| Error(StatusCode::UNPROCESSABLE_ENTITY, "report is not UTF-8"))?;
    let evidence = json!({"run_id":id,"attempt_id":q.attempt_id,"sha256":hash,"bytes":size});
    let output = ext::invoke(
        data,
        pin,
        "parse",
        json!({"report":evidence}),
        json!({"text":text}),
        std::time::Duration::from_secs(3),
    )
    .await
    .map_err(|_| {
        Error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "report parser failed or returned invalid counts",
        )
    })?;
    if output["evidence"] != json!([evidence]) {
        return Err(Error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "report evidence does not match this attempt",
        ));
    }
    Ok(Json(
        json!({"identity":pin,"artifact":spec.artifact,"result":output}),
    ))
}
