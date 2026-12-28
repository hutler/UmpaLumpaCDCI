//! Attempt-scoped uploads into an immutable content-addressed store.
use super::managed_worker::Binding;
use super::{Error, Id, MISSING, Shared, Store, UNAUTHORIZED, bearer, can_read};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use smelter_protocol::Assignment;
use sqlx::{Row, SqliteConnection};
use std::path::{Path, PathBuf};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
};
use tokio_util::io::ReaderStream;

pub(super) mod ingest;

const HASH: &str = "x-smelter-sha256";
const INVALID: Error = Error(
    StatusCode::UNPROCESSABLE_ENTITY,
    "invalid artifact size or SHA-256",
);
const FORBIDDEN: Error = Error(
    StatusCode::FORBIDDEN,
    "artifact not authorized for this attempt",
);

pub(super) fn routes() -> Router<Shared> {
    worker_routes().route("/runs/{id}/artifacts", get(list))
}

pub(super) fn worker_routes() -> Router<Shared> {
    Router::new()
        .route("/attempts/{attempt}/artifact", put(upload))
        .route("/runs/{id}/artifact", get(download))
}

pub(super) async fn init(pool: &mut SqliteConnection) -> Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS artifacts (
        run_id TEXT NOT NULL REFERENCES runs(run_id),
        job_id TEXT NOT NULL, attempt_id TEXT NOT NULL,
        path TEXT NOT NULL, sha256 TEXT NOT NULL, size INTEGER NOT NULL,
        PRIMARY KEY(run_id, attempt_id, path))",
    )
    .execute(&mut *pool)
    .await?;
    // Independent of the public protocol and SQLite user_version.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS artifact_uploads (
         stage TEXT PRIMARY KEY NOT NULL, sha256 TEXT)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub(super) async fn assess(
    store: &Store,
    run_id: &str,
    success: bool,
) -> Result<Option<&'static str>> {
    let Some(job) = store.assignment(run_id).await? else {
        return Ok(None);
    };
    let game = job.artifacts.iter().any(|path| path == "game.jsonl");
    if !success && !game {
        return Ok(None);
    }
    let uploaded = available(store, run_id, true).await?;
    let missing = job.artifacts.iter().any(|path| {
        !(game && matches!(path.as_str(), "screen.png" | "crash.dmp"))
            && !uploaded.iter().any(|item| &item.path == path)
    });
    if game && let Some(reason) = super::game::assess(store, run_id, uploaded).await? {
        return Ok(Some(reason));
    }
    Ok(missing.then_some("incomplete artifacts"))
}

#[derive(Deserialize)]
struct ArtifactQuery {
    path: String,
    attempt_id: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Artifact {
    run_id: String,
    job_id: String,
    attempt_id: String,
    pub(super) path: String,
    pub(super) sha256: String,
    pub(super) size: i64,
}

pub(super) fn directory(store: &Store) -> PathBuf {
    store.logs.with_file_name("artifacts")
}

async fn attempt(
    store: &Store,
    headers: &HeaderMap,
    id: &str,
    worker: Option<&Binding>,
) -> Result<Box<Assignment>, Error> {
    let agent = if let Some(w) = worker {
        w.live(id).map_err(|_| FORBIDDEN)?;
        w.agent().to_owned()
    } else {
        store.agent(bearer(headers)?).await?.ok_or(UNAUTHORIZED)?
    };
    let run: Option<String> = sqlx::query_scalar(
        "SELECT run_id FROM runs WHERE agent_id=? AND attempt_id=? AND status='running'",
    )
    .bind(agent)
    .bind(id)
    .fetch_optional(&store.pool)
    .await
    .map_err(anyhow::Error::from)?;
    store
        .assignment(&run.ok_or(FORBIDDEN)?)
        .await?
        .ok_or(FORBIDDEN)
}

async fn upload(
    State(app): State<Shared>,
    Id(id): Id<String>,
    Query(q): Query<ArtifactQuery>,
    headers: HeaderMap,
    binding: Option<axum::Extension<Binding>>,
    body: Body,
) -> Result<StatusCode, Error> {
    let store = &app.store;
    let worker = binding.as_deref();
    let job = attempt(store, &headers, &id, worker).await?;
    if !job.artifacts.contains(&q.path) {
        return Err(FORBIDDEN);
    }
    let hash = headers
        .get(HASH)
        .and_then(|v| v.to_str().ok())
        .ok_or(INVALID)?;
    let size = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|n| n.parse::<i64>().ok())
        .filter(|n| *n >= 0)
        .ok_or(INVALID)?;
    let dir = directory(store);
    tokio::fs::create_dir_all(&dir).await?;
    let (name, file, stage) = ingest::begin(store, &dir).await?;
    let body = if let Some(w) = worker.cloned() {
        let id = id.clone();
        Body::from_stream(body.into_data_stream().map(move |chunk| {
            w.live(&id)
                .map_err(|_| std::io::Error::other("expired worker lease"))?;
            chunk.map_err(std::io::Error::other)
        }))
    } else {
        body
    };
    let result = match receive(file, stage, body, hash, size).await {
        Ok(stage) => publish(store, stage, &name, hash, size, &id, (&q.path, worker)).await,
        Err(err) => Err(err),
    };
    if result.is_err() {
        // A competing receiver may be about to commit a reference to the same hash.
        // Do not wait for the exclusive lock while holding a reader or SQLite writer.
        let _guard = store.retention.write().await;
        ingest::recover(&mut *store.pool.acquire().await?, &dir, Some(&name)).await?;
    }
    result
}

async fn publish(
    store: &Store,
    stage: tempfile::TempPath,
    name: &str,
    hash: &str,
    size: i64,
    id: &str,
    (path, worker): (&str, Option<&Binding>),
) -> Result<StatusCode, Error> {
    let dir = directory(store);
    // Receive over the network without a lock. From the moment the blob can
    // be observed until its reference is committed, cleanup must not unlink it.
    let _guard = store.retention.read().await;
    if !dir.join(hash).try_exists()? {
        sqlx::query("UPDATE artifact_uploads SET sha256=? WHERE stage=?")
            .bind(hash)
            .bind(name)
            .execute(&store.pool)
            .await?;
    }
    persist(stage, &dir, hash, size).await?;
    // Re-check the lease after streaming. A stale completion cannot publish
    // an artifact and an existing path never changes to a different digest.
    let mut tx = store.pool.begin().await?;
    if let Some(w) = worker {
        w.live(id).map_err(|_| FORBIDDEN)?;
    }
    let rows = sqlx::query(
        "INSERT INTO artifacts (run_id,job_id,attempt_id,path,sha256,size)
        SELECT run_id,job_id,attempt_id,?,?,? FROM runs WHERE attempt_id=? AND status='running'
        AND NOT EXISTS (SELECT 1 FROM game_reports gr WHERE gr.attempt_id=runs.attempt_id)
        ON CONFLICT(run_id,attempt_id,path) DO NOTHING",
    )
    .bind(path)
    .bind(hash)
    .bind(size)
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(anyhow::Error::from)?
    .rows_affected();
    if rows != 1 && (worker.is_none() || !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM artifacts WHERE attempt_id=? AND path=? AND sha256=? AND size=?)").bind(id).bind(path).bind(hash).bind(size).fetch_one(&mut *tx).await?) {
        return Err(Error(StatusCode::CONFLICT, "stale or duplicate artifact"));
    }
    sqlx::query("DELETE FROM artifact_uploads WHERE stage=?")
        .bind(name)
        .execute(&mut *tx)
        .await?;
    if let Some(w) = worker {
        w.live(id).map_err(|_| FORBIDDEN)?;
    }
    tx.commit().await?;
    Ok(StatusCode::CREATED)
}

async fn receive(
    file: std::fs::File,
    stage: tempfile::TempPath,
    body: Body,
    hash: &str,
    size: i64,
) -> Result<tempfile::TempPath, Error> {
    if hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(INVALID);
    }
    let mut file = File::from_std(file);
    let mut stream = body.into_data_stream();
    let mut digest = Sha256::new();
    let mut count = 0i64;
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|_| INVALID)?;
        count += bytes.len() as i64;
        if count > size {
            return Err(INVALID);
        }
        file.write_all(&bytes).await?;
        digest.update(&bytes);
    }
    if count != size || format!("{:x}", digest.finalize()) != hash {
        return Err(INVALID);
    }
    file.flush().await?;
    file.sync_all().await?;
    drop(file);
    Ok(stage)
}

async fn persist(
    stage: tempfile::TempPath,
    dir: &Path,
    hash: &str,
    size: i64,
) -> Result<(), Error> {
    let path = dir.join(hash);
    if let Err(e) = stage.persist_noclobber(&path) {
        if e.error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(e.error.into());
        }
        verified(&path, hash, size).await?;
    }
    Ok(())
}

/// Verify and rewind the same file descriptor before serving any bytes.
pub(super) async fn verified(path: &Path, hash: &str, size: i64) -> Result<File> {
    let mut file = File::open(path).await.context("artifact file missing")?;
    ensure!(
        file.metadata().await?.len() == size as u64,
        "artifact length mismatch"
    );
    let mut buffer = vec![0; 64 * 1024];
    let mut digest = Sha256::new();
    loop {
        let n = file.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    ensure!(
        format!("{:x}", digest.finalize()) == hash,
        "artifact digest mismatch"
    );
    file.rewind().await?;
    Ok(file)
}

// Use one rule for reader access and offline storage accounting. Internal
// inspectors may additionally see the active attempt while assessing a game.
pub(super) const READABLE: &str = "(r.status='succeeded'
          OR (r.status='failed' AND g.report IS NOT NULL AND
             (a.path IN ('game.jsonl','junit.xml','screen.png','crash.dmp')
              OR a.path=json_extract(g.report,'$.build.package'))))";

async fn available(store: &Store, id: &str, inspecting: bool) -> Result<Vec<Artifact>> {
    let rows = sqlx::query(&format!(
        "SELECT a.* FROM artifacts a JOIN runs r
        ON a.run_id=r.run_id AND a.attempt_id=r.attempt_id
        LEFT JOIN game_reports g ON g.run_id=r.run_id AND g.attempt_id=r.attempt_id
        WHERE r.run_id=? AND ({READABLE} OR (? AND r.status='running'))
        ORDER BY a.path"
    ))
    .bind(id)
    .bind(inspecting)
    .fetch_all(&store.pool)
    .await?;
    rows.into_iter()
        .map(|r| {
            Ok(Artifact {
                run_id: r.try_get("run_id")?,
                job_id: r.try_get("job_id")?,
                attempt_id: r.try_get("attempt_id")?,
                path: r.try_get("path")?,
                sha256: r.try_get("sha256")?,
                size: r.try_get("size")?,
            })
        })
        .collect()
}

async fn list(
    State(app): State<Shared>,
    Id(id): Id<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<Artifact>>, Error> {
    if !can_read(&app, &headers) {
        return Err(UNAUTHORIZED);
    }
    app.store.get(&id).await?.ok_or(MISSING)?;
    Ok(Json(available(&app.store, &id, false).await?))
}

async fn download(
    State(app): State<Shared>,
    Id(id): Id<String>,
    Query(q): Query<ArtifactQuery>,
    headers: HeaderMap,
    binding: Option<axum::Extension<Binding>>,
) -> Result<Response, Error> {
    let store = &app.store;
    let mut scoped = None;
    if binding.is_some() || !can_read(&app, &headers) {
        let attempt_id = q.attempt_id.ok_or(UNAUTHORIZED)?;
        let job = attempt(store, &headers, &attempt_id, binding.as_deref()).await?;
        if let Some(axum::Extension(b)) = binding {
            let input = job
                .inputs
                .iter()
                .find(|a| a.run_id == id && a.path == q.path)
                .ok_or(FORBIDDEN)?;
            scoped = Some((
                b,
                attempt_id,
                input.attempt_id.clone(),
                input.sha256.clone(),
            ));
        }
        if store
            .get(&id)
            .await?
            .is_none_or(|run| run.status != smelter_protocol::Status::Succeeded)
            || !job
                .inputs
                .iter()
                .any(|a| a.run_id == id && a.path == q.path)
        {
            return Err(FORBIDDEN);
        }
    }
    let item = available(store, &id, false)
        .await?
        .into_iter()
        .find(|f| f.path == q.path)
        .ok_or(Error(StatusCode::NOT_FOUND, "artifact unavailable"))?;
    let file = verified(
        &directory(store).join(&item.sha256),
        &item.sha256,
        item.size,
    )
    .await?;
    if let Some((worker, attempt, source, hash)) = scoped {
        worker.live(&attempt).map_err(|_| FORBIDDEN)?;
        if (!source.is_empty() && source != item.attempt_id)
            || (!hash.is_empty() && hash != item.sha256)
        {
            return Err(FORBIDDEN);
        }
        let s = ReaderStream::new(file).map(move |bytes| {
            worker
                .live(&attempt)
                .map_err(|_| std::io::Error::other("expired worker lease"))?;
            bytes
        });
        return Ok((
            [
                (
                    header::CONTENT_TYPE.as_str(),
                    "application/octet-stream".to_owned(),
                ),
                (header::CONTENT_LENGTH.as_str(), item.size.to_string()),
                (HASH, item.sha256),
            ],
            Body::from_stream(s),
        )
            .into_response());
    }
    Ok(stream(file, &item.sha256, item.size))
}

pub(super) fn stream(file: File, hash: &str, size: i64) -> Response {
    (
        [
            (
                header::CONTENT_TYPE.as_str(),
                "application/octet-stream".to_owned(),
            ),
            (header::CONTENT_LENGTH.as_str(), size.to_string()),
            (HASH, hash.to_owned()),
        ],
        Body::from_stream(ReaderStream::new(file)),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    async fn save(dir: &Path, body: Body, hash: &str, size: i64) -> Result<(), Error> {
        let (file, stage) = tempfile::NamedTempFile::new_in(dir)?.into_parts();
        persist(
            receive(file, stage, body, hash, size).await?,
            dir,
            hash,
            size,
        )
        .await
    }
    #[tokio::test]
    async fn staged_content_is_verified_before_publish_and_before_read() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let hash = format!("{:x}", Sha256::digest("payload"));
        let path = dir.path().join(&hash);
        for (bytes, size) in [("pay", 7), ("payloab", 7), ("payload", 6)] {
            assert!(
                save(dir.path(), Body::from(bytes), &hash, size)
                    .await
                    .is_err()
            );
            assert!(!path.exists());
        }
        for _ in 0..2 {
            assert!(
                save(dir.path(), Body::from("payload"), &hash, 7)
                    .await
                    .is_ok()
            );
        }
        assert_eq!(dir.path().read_dir()?.count(), 1);
        assert!(verified(&path, &hash, 7).await.is_ok());
        tokio::fs::write(&path, "payloab").await?;
        assert!(verified(&path, &hash, 7).await.is_err());
        assert!(
            save(dir.path(), Body::from("payload"), &hash, 7)
                .await
                .is_err()
        );
        Ok(())
    }
}
