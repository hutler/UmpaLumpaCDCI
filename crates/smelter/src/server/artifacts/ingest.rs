//! A private journal bridges filesystem publication and SQLite ownership.
//! A receiver may be dropped at any await, including a failed HTTP response.
use super::{Path, Result, SqliteConnection, Store, ensure};
use crate::server::operations::regular;
use std::{fs, io};

const PREFIX: &str = ".smelter-upload-";

pub(super) async fn begin(
    store: &Store,
    dir: &Path,
) -> Result<(String, fs::File, tempfile::TempPath)> {
    ensure!(regular(dir)?.is_dir(), "invalid artifact directory");
    let (file, stage) = tempfile::Builder::new()
        .prefix(PREFIX)
        .rand_bytes(16)
        .tempfile_in(dir)?
        .into_parts();
    let name = stage.file_name().unwrap().to_str().unwrap().to_owned();
    sqlx::query("INSERT INTO artifact_uploads(stage) VALUES(?)")
        .bind(&name)
        .execute(&store.pool)
        .await?;
    Ok((name, file, stage))
}

pub(in crate::server) fn digest_name(name: &str) -> bool {
    name.len() == 64
        && name
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn remove(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
        Ok(_) => {
            ensure!(regular(path)?.is_file(), "invalid artifact file");
            fs::remove_file(path)?;
            Ok(())
        }
    }
}

/// Caller owns the server lock before accepting traffic, a private backup
/// copy, or the exclusive retention lock for one completed request.
pub(in crate::server) async fn recover(
    db: &mut SqliteConnection,
    dir: &Path,
    stage: Option<&str>,
) -> Result<()> {
    if stage.is_none() && !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='artifact_uploads')"
    ).fetch_one(&mut *db).await? {
        return Ok(());
    }
    let pending = if let Some(name) = stage {
        sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT stage,sha256 FROM artifact_uploads WHERE stage=?",
        )
        .bind(name)
        .fetch_all(&mut *db)
        .await?
    } else {
        sqlx::query_as("SELECT stage,sha256 FROM artifact_uploads")
            .fetch_all(&mut *db)
            .await?
    };
    if !pending.is_empty() && dir.try_exists()? {
        ensure!(regular(dir)?.is_dir(), "invalid artifact directory");
    }
    for (name, hash) in pending {
        ensure!(
            name.strip_prefix(PREFIX)
                .is_some_and(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_alphanumeric())),
            "invalid upload marker"
        );
        remove(&dir.join(&name))?;
        if let Some(hash) = hash {
            ensure!(digest_name(&hash), "invalid upload digest");
            let shared = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM artifacts WHERE sha256=?)",
            )
            .bind(&hash)
            .fetch_one(&mut *db)
            .await?;
            if !shared {
                remove(&dir.join(hash))?;
            }
        }
        sqlx::query("DELETE FROM artifact_uploads WHERE stage=?")
            .bind(name)
            .execute(&mut *db)
            .await?;
    }
    Ok(())
}
