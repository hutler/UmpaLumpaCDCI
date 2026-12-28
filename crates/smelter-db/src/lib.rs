//! Shared schema inspection for the server, doctor and the signed installer.
use anyhow::{Result, ensure};
use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};
use std::{fs, path::Path};

mod psina;
pub use psina::{
    Catalogue, LegacyPsina, MaintenanceDenied, Mode, catalogue, check_directory, check_open,
    ensure_unlinked, init_psina, inspect_directory, switch_mode,
};

/// Caller holds the maintenance lock. Close the connection before dropping
/// the returned staging guard, particularly on Windows.
pub async fn snapshot(
    path: &Path,
    wal: &Path,
) -> Result<(SqliteConnection, Option<tempfile::TempDir>)> {
    // A read-only SQLite connection can still create -wal and -shm. Immutable
    // mode ignores pending WAL pages, so replay those on a private copy only.
    ensure!(
        path.symlink_metadata()?.is_file(),
        "expected a regular database"
    );
    let mut staging = None;
    let settings = SqliteConnectOptions::new().read_only(true);
    let has_wal = match wal.symlink_metadata() {
        Ok(m) => {
            ensure!(m.is_file(), "expected a regular WAL");
            m.len() > 0
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    let settings = if has_wal {
        let stage = tempfile::tempdir()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700))?;
        }
        let copy = stage.path().join("smelter.db");
        fs::copy(path, &copy)?;
        fs::copy(wal, stage.path().join("smelter.db-wal"))?;
        staging = Some(stage);
        settings.filename(copy)
    } else {
        settings.filename(path).immutable(true)
    };
    Ok((SqliteConnection::connect_with(&settings).await?, staging))
}

pub async fn schema(path: &Path, wal: &Path) -> Result<i64> {
    inspect(path, wal, false).await
}

/// Existing release manifests do not attest to PSina support. Do not select
/// any other version of the server for a linked installation, even on schema 9.
pub async fn switchable_schema(path: &Path, wal: &Path) -> Result<i64> {
    inspect(path, wal, true).await
}

async fn inspect(path: &Path, wal: &Path, switching: bool) -> Result<i64> {
    let (mut db, _stage) = snapshot(path, wal).await?;
    let result = async {
        if switching {
            ensure_unlinked(&mut db).await?;
        }
        check_open(&mut db, false).await?;
        let version = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut db)
            .await?;
        ensure!((1..=10).contains(&version), "unsupported schema");
        Ok(version)
    }
    .await;
    db.close().await?;
    result
}

async fn check_core(db: &mut SqliteConnection) -> Result<()> {
    sqlx::query("SELECT run_id,status FROM runs LIMIT 0")
        .execute(&mut *db)
        .await?;
    sqlx::query("SELECT id,digest FROM agents LIMIT 0")
        .execute(db)
        .await?;
    Ok(())
}
