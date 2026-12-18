//! Game evidence is a snapshot, not a live query over the newest successful run.
//! Evaluate it once, between the worker's Finished frame and Store::finish.
//! No worker path is ever interpreted as a filesystem path on the server.
mod format;
mod image;
#[cfg(test)]
mod tests;

use super::{
    Error, Id, Shared, Store,
    artifacts::{self, Artifact},
    digest,
};
use anyhow::{Context, Result, ensure};
use axum::{Json, extract::State, http::StatusCode};
use format::{Game, Junit, Status};
use image::Image;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

const MIB: i64 = 1024 * 1024;
const INVALID: &str = "invalid game report or evidence";

pub(super) async fn get(
    State(app): State<Shared>,
    Id(id): Id<String>,
) -> Result<Json<Value>, Error> {
    let data: Option<Option<String>> = sqlx::query_scalar(
        "SELECT g.report FROM game_reports g JOIN runs r USING(run_id,attempt_id)
         WHERE r.run_id=? AND r.status IN ('succeeded','failed')",
    )
    .bind(id)
    .fetch_optional(&app.store.pool)
    .await
    .map_err(anyhow::Error::from)?;
    let data = data
        .ok_or(Error(StatusCode::NOT_FOUND, "game report unavailable"))?
        .ok_or(Error(StatusCode::UNPROCESSABLE_ENTITY, INVALID))?;
    Ok(Json(
        serde_json::from_str(&data).map_err(anyhow::Error::from)?,
    ))
}

async fn read(store: &Store, hash: &str, size: i64, max: i64) -> Result<Vec<u8>> {
    ensure!((1..=max).contains(&size), "invalid evidence size");
    let file = artifacts::verified(&artifacts::directory(store).join(hash), hash, size).await?;
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(size as u64 + 1).read_to_end(&mut bytes).await?;
    ensure!(bytes.len() == size as usize, "unexpected evidence length");
    Ok(bytes)
}

fn evidence(item: &Artifact) -> Value {
    json!({"path":item.path,"sha256":item.sha256,"size":item.size})
}

async fn image(store: &Store, item: &Value) -> Result<Image> {
    let bytes = read(
        store,
        item["sha256"].as_str().context("missing screenshot")?,
        item["size"].as_i64().context("missing size")?,
        40 * MIB,
    )
    .await?;
    tokio::task::spawn_blocking(move || Image::decode(&bytes)).await?
}

// Use the same frozen green frontier, trust level, project and job name as
// diagnostics. Prefer an older compatible game over a newer unrelated scene.
async fn prior(store: &Store, id: &str, key: &str) -> Result<Option<Value>> {
    let data: Option<String> = sqlx::query_scalar(
        "SELECT g.report FROM runs r JOIN diagnostic_history h USING(pipeline_id)
         JOIN diagnostic_history old ON old.scope=h.scope
         JOIN green ON green.pipeline_id=old.pipeline_id AND green.seq<=h.green_limit
         JOIN runs prev ON prev.pipeline_id=old.pipeline_id AND prev.name=r.name
         JOIN game_reports g ON g.run_id=prev.run_id AND g.attempt_id=prev.attempt_id
         WHERE r.run_id=? AND prev.current=1 AND prev.status='succeeded' AND g.report IS NOT NULL
         ORDER BY (g.comparison_key=?) DESC,green.seq DESC LIMIT 1",
    )
    .bind(id)
    .bind(key)
    .fetch_optional(&store.pool)
    .await?;
    Ok(data.map(|s| serde_json::from_str(&s)).transpose()?)
}

struct Decision {
    key: String,
    report: Value,
    failure: Option<&'static str>,
}

async fn evaluate(store: &Store, id: &str, items: &[Artifact]) -> Result<Decision> {
    let find = |path: &str| items.iter().find(|f| f.path == path);
    let events = find("game.jsonl").context("missing game.jsonl")?;
    let journal = find("junit.xml").context("missing junit.xml")?;
    let events = read(store, &events.sha256, events.size, MIB).await?;
    let xml = read(store, &journal.sha256, journal.size, 2 * MIB).await?;
    let (game, junit) = tokio::task::spawn_blocking(move || -> Result<_> {
        Ok((Game::parse(&events)?, Junit::parse(&xml)?))
    })
    .await??;
    // Artifact insertion already streamed and verified the complete package
    // against this SHA-256. Do not copy multi-GB games into memory.
    let package = find(&game.build.package).context("package not uploaded")?;
    ensure!(
        package.size > 0 && package.sha256 == game.build.sha256,
        "package digest mismatch"
    );
    let dump = find("crash.dmp");
    if let Some(item) = dump {
        ensure!(
            game.result.status == Status::Crash && item.size > 0,
            "unexpected dump"
        );
    }
    let mut screenshot = find("screen.png").map(evidence);
    let mut current = None;
    if let Some(item) = screenshot.as_mut() {
        let frame = image(store, item).await?;
        item["width"] = json!(frame.width);
        item["height"] = json!(frame.height);
        current = Some(frame);
    }
    let passed = game.result.status == Status::Passed;
    ensure!(
        !passed || game.result.max_diff.is_none() || current.is_some(),
        "missing screenshot"
    );

    let mut build = serde_json::to_value(&game.build)?;
    build["size"] = json!(package.size);
    let scene = serde_json::to_value(&game.scene)?;
    let key = digest(
        &json!([
            scene,
            game.build.cpu,
            game.build.os,
            game.build.gpu,
            game.build.driver
        ])
        .to_string(),
    );
    let mut reason = None;
    let mut baseline = None;
    let mut visual = None;
    let mut delta = None;
    let mut compatible = true;
    if let Some(base) = prior(store, id, &key).await? {
        if ["gpu", "driver", "cpu", "os"]
            .iter()
            .any(|k| base["build"][k] != build[k])
        {
            compatible = false;
            reason = Some("incompatible GPU, driver, CPU or OS");
        } else if base["scene"] != scene {
            compatible = false;
            reason = Some("different scene, camera, time, seed, settings or warmup");
        } else {
            if let Some(frame) = current {
                let previous = &base["screenshot"];
                if previous.is_null() {
                    reason = Some("baseline has no screenshot");
                } else if previous["width"] != frame.width || previous["height"] != frame.height {
                    compatible = false;
                    reason = Some("different screenshot resolution");
                } else {
                    visual = frame.compare(&image(store, previous).await?);
                }
            }
            if compatible {
                let perf = &base["performance"];
                baseline = Some(
                    json!({"run_id":base["run_id"],"attempt_id":base["attempt_id"],
                    "sha256":base["build"]["sha256"],"size":base["build"]["size"],
                    "median_ms":perf["median_ms"],"screenshot":base["screenshot"]}),
                );
                if game.timed() && perf["comparable"] == true {
                    delta = game
                        .median
                        .zip(perf["median_ms"].as_f64())
                        .map(|(new, old)| new - old);
                } else if reason.is_none() {
                    reason =
                        Some("performance requires a known GPU, warmup and at least three samples");
                }
            }
        }
    } else {
        reason = Some("no previous green game for this project and job");
    }
    let mut violations = Vec::new();
    if let Some(reason) = match game.result.status {
        Status::Passed => None,
        Status::Failed => Some("game failed"),
        Status::Crash => Some("game crashed"),
        Status::Timeout => Some("game timed out"),
    } {
        violations.push(reason);
    }
    if junit.failed > 0 || junit.passed == 0 {
        violations.push("JUnit failure or no passed cases");
    }
    if game
        .result
        .max_bytes
        .is_some_and(|max| package.size as u64 > max)
    {
        violations.push("package size exceeds max_bytes");
    }
    if let Some(limit) = game.result.max_frame_ms
        && passed
    {
        if !game.timed() {
            violations
                .push("max_frame_ms requires known hardware, warmup and at least three samples");
        } else if compatible && game.median.is_some_and(|ms| ms > limit) {
            violations.push("median frame time exceeds max_frame_ms");
        }
    }
    if let Some(limit) = game.result.max_diff
        && visual.as_ref().is_some_and(|v| v.diff > limit)
    {
        violations.push("visual difference exceeds max_diff");
    }
    let run = store.get(id).await?.context("missing run")?;
    let failure = violations.first().copied();
    let report = json!({
        "run_id":id,"attempt_id":run.attempt_id,"job_id":run.job_id,"agent_id":run.agent_id,
        "build":build,"scene":scene,"result":game.result,"junit":junit,"screenshot":screenshot,
        "dump":dump.map(evidence),"performance":{"samples":game.samples,"warmup":game.scene.warmup,
            "median_ms":game.median,"delta_ms":delta,"comparable":game.timed()},
        "baseline":baseline,"comparison_reason":reason,"visual":visual,
        "verdict":if failure.is_some(){"failed"}else{"passed"},"violations":violations
    });
    Ok(Decision {
        key,
        report,
        failure,
    })
}

pub(super) async fn assess(
    store: &Store,
    id: &str,
    items: Vec<Artifact>,
) -> Result<Option<&'static str>> {
    static CHECKS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let _permit = CHECKS.acquire().await?;
    let (key, report, failure) = match evaluate(store, id, &items).await {
        Ok(decision) => (
            Some(decision.key),
            Some(decision.report.to_string()),
            decision.failure,
        ),
        Err(_) => (None, None, Some(INVALID)),
    };
    // Sealing prevents late writes. If the set changed while decoding, reject
    // the attempt rather than attaching a file that has not been validated.
    let written=sqlx::query(
        "INSERT INTO game_reports(run_id,attempt_id,comparison_key,report,package_sha256)
         SELECT run_id,attempt_id,?,?,json_extract(?,'$.build.sha256') FROM runs r
         WHERE run_id=? AND status='running'
           AND (SELECT count(*) FROM artifacts a WHERE a.run_id=r.run_id AND a.attempt_id=r.attempt_id)=?"
    ).bind(key).bind(&report).bind(&report).bind(id).bind(items.len() as i64)
    .execute(&store.pool).await?.rows_affected();
    Ok(if written == 1 { failure } else { Some(INVALID) })
}
