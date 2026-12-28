//! Offline maintenance: hold the server lock, work on a private sibling
//! directory, expose it by rename only after checking both SQLite and files.
use super::{ROLE_TOKENS, Store, lock_data, secret};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};
use tempfile::{NamedTempFile, TempDir};

mod artifact_storage;
pub(crate) use artifact_storage::audit_artifacts;

const ROTATING: &str = ".rotation-pending";

pub(super) fn rotation_complete(data: &Path) -> Result<()> {
    ensure!(
        !data.join(ROTATING).try_exists()?,
        "interrupted token rotation: repeat rotate-tokens --confirm before serving"
    );
    Ok(())
}

#[derive(Serialize, PartialEq, Eq)]
struct Entry {
    sha256: String,
    size: u64,
}

type Inventory = BTreeMap<String, Entry>;

pub(super) fn regular(path: &Path) -> Result<fs::Metadata> {
    let meta = path.symlink_metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "reparse point in data directory"
        );
    }
    ensure!(
        meta.is_file() || meta.is_dir(),
        "link or special file in data directory"
    );
    Ok(meta)
}

fn require_new(dest: &Path) -> Result<()> {
    match dest.symlink_metadata() {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
        Ok(_) => anyhow::bail!("destination must be new"),
    }
}

// tempfile wraps creation errors with the full private staging path.
fn temp_error(err: io::Error) -> io::Error {
    if err.raw_os_error().is_some() {
        err
    } else {
        err.kind().into()
    }
}

fn stage(source: &Path, dest: &Path) -> Result<TempDir> {
    ensure!(regular(source)?.is_dir(), "expected a directory");
    require_new(dest)?;
    let absolute = std::path::absolute(dest)?;
    let parent = absolute
        .parent()
        .context("missing parent")?
        .canonicalize()?;
    ensure!(
        !parent.starts_with(source.canonicalize()?),
        "destination inside source"
    );
    let tmp = tempfile::tempdir_in(parent).map_err(temp_error)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700))?;
    }
    Ok(tmp)
}

pub(super) fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

// Windows rejects a directory rename while even a shareable child file
// is open (5) or the directory itself is locked (32). Retry only this
// local rename, never the copy, migrations or token rotation.
#[cfg(windows)]
fn rename_new(from: &Path, to: &Path, mut wait: impl FnMut(std::time::Duration)) -> Result<()> {
    let mut delays = [20, 40, 80, 160, 320].into_iter();
    loop {
        require_new(to)?;
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(err) => {
                if matches!(err.raw_os_error(), Some(5 | 32))
                    && let Some(ms) = delays.next()
                {
                    wait(std::time::Duration::from_millis(ms));
                    continue;
                }
                return Err(err.into());
            }
        }
    }
}

fn activate(tmp: TempDir, path: &Path) -> Result<()> {
    sync_dir(tmp.path())?;
    #[cfg(windows)]
    rename_new(tmp.path(), path, std::thread::sleep)?;
    #[cfg(not(windows))]
    {
        require_new(path)?;
        fs::rename(tmp.path(), path)?;
    }
    sync_dir(
        std::path::absolute(path)?
            .parent()
            .context("missing parent")?,
    )
}

// Walk actual paths on disk, never paths provided by an untrusted manifest.
// Recompute the digest from the copy before exposing it as a valid backup.
fn walk(root: &Path, destination: Option<&Path>, budget: u64, backup: bool) -> Result<Inventory> {
    let mut remaining = budget;
    let mut entries = Inventory::new();
    let mut dirs = vec![PathBuf::new()];
    while let Some(dir) = dirs.pop() {
        ensure!(
            dir.components().count() <= 128,
            "too many nested directories"
        );
        for item in fs::read_dir(root.join(&dir))? {
            let item = item?;
            let relative = dir.join(item.file_name());
            let name = relative
                .to_str()
                .context("non-UTF8 backup path")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            ensure!(!name.contains('\\'), "unsupported path");
            if backup
                && matches!(
                    name.as_str(),
                    "server.lock" | "extensions.lock" | "smelter.db-shm"
                )
            {
                continue;
            }
            let meta = regular(&item.path())?;
            if meta.is_dir() {
                if let Some(target) = destination {
                    fs::create_dir(target.join(&relative))?;
                }
                dirs.push(relative);
                continue;
            }
            remaining = remaining
                .checked_sub(meta.len())
                .context("backup size limit exceeded")?;
            let mut reader = File::open(item.path())?;
            if let Some(target) = destination {
                let mut options = File::options();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                let mut writer = options
                    .create_new(true)
                    .write(true)
                    .open(target.join(&relative))?;
                ensure!(
                    io::copy(&mut reader, &mut writer)? == meta.len(),
                    "incomplete copy"
                );
                writer.sync_all()?;
            } else {
                let mut hash = Sha256::new();
                let size = io::copy(&mut reader, &mut hash)?;
                ensure!(size == meta.len(), "incomplete read");
                entries.insert(
                    name,
                    Entry {
                        sha256: hex::encode(hash.finalize()),
                        size,
                    },
                );
            }
        }
        if let Some(target) = destination {
            sync_dir(&target.join(&dir))?;
        }
    }
    Ok(entries)
}

fn manifest(files: &Inventory) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&(1, files))?)
}

async fn database(data: &Path, linked: bool) -> Result<SqliteConnection> {
    let path = data.join("smelter.db");
    ensure!(regular(&path)?.is_file(), "missing database");
    let mut db =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path)).await?;
    if linked {
        ensure!(
            smelter_db::check_open(&mut db, true).await?,
            "PSina linked catalogue required"
        );
    } else {
        smelter_db::ensure_unlinked(&mut db).await?;
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut db)
            .await?;
        ensure!(
            (1..=10).contains(&version),
            "unsupported server schema {version}"
        );
    }
    ensure!(
        sqlx::query_scalar::<_, String>("PRAGMA integrity_check")
            .fetch_one(&mut db)
            .await?
            == "ok",
        "SQLite integrity check failed"
    );
    ensure!(
        sqlx::query("PRAGMA foreign_key_check")
            .fetch_optional(&mut db)
            .await?
            .is_none(),
        "SQLite foreign key check failed"
    );
    Ok(db)
}

// Plan moves against the staged filesystem, including directories and the
// host's case rules. A 1.1.0 backup can contain both a reinstalled registry
// and its disabled predecessor. Never replace a previous generation.
fn quarantine_plan(data: &Path) -> Result<Vec<(&'static str, String)>> {
    let mut moves = Vec::new();
    for name in [
        "extensions.json",
        "extension-resources.json",
        "events.json",
        "publishers.json",
        "ai.json",
        "steam.json",
        "destinations.json",
        "deploy.json",
    ] {
        let path = data.join(name);
        if !path.try_exists()? {
            continue;
        }
        ensure!(
            regular(&path)?.is_file(),
            "expected configuration file: {name}"
        );
        let mut target = format!("{name}.disabled");
        let mut suffix = 0u64;
        while data.join(&target).try_exists()? {
            suffix += 1;
            target = format!("{name}.disabled.{suffix}");
        }
        moves.push((name, target));
    }
    Ok(moves)
}

async fn validate(data: &Path, files: &Inventory, linked: bool) -> Result<()> {
    for name in ["admin.token", "key.pem", "cert.pem", "smelter.db"] {
        ensure!(files.contains_key(name), "incomplete server data: {name}");
    }
    for name in ROLE_TOKENS {
        let path = data.join(name);
        ensure!(
            !path.try_exists()? || regular(&path)?.is_file(),
            "expected token file: {name}"
        );
    }
    let mut db = database(data, linked).await?;
    let logs: Vec<String> =
        sqlx::query_scalar("SELECT run_id FROM runs WHERE status IN ('succeeded','failed')")
            .fetch_all(&mut db)
            .await?;
    for id in logs {
        ensure!(
            files.contains_key(&format!("logs/{id}.log")),
            "missing completed log"
        );
    }
    if sqlx::query("SELECT 1 FROM sqlite_master WHERE type='table' AND name='artifacts'")
        .fetch_optional(&mut db)
        .await?
        .is_some()
    {
        let blobs: Vec<(String, i64)> =
            sqlx::query_as("SELECT DISTINCT sha256,size FROM artifacts")
                .fetch_all(&mut db)
                .await?;
        for (sha, size) in blobs {
            ensure!(
                files
                    .get(&format!("artifacts/{sha}"))
                    .is_some_and(|e| e.sha256 == sha && size >= 0 && e.size == size as u64),
                "artifact missing or damaged"
            );
        }
    }
    db.close().await?;
    Ok(())
}

async fn preflight(data: &Path) -> Result<()> {
    smelter_db::switchable_schema(&data.join("smelter.db"), &data.join("smelter.db-wal")).await?;
    Ok(())
}

async fn journal(db: &mut SqliteConnection, action: &str, evidence: Value) -> Result<()> {
    sqlx::query("INSERT INTO m10_maintenance(action,evidence) VALUES(?,?)")
        .bind(action)
        .bind(evidence.to_string())
        .execute(db)
        .await?;
    Ok(())
}

#[cfg(test)]
pub(crate) async fn backup(data: &Path, out: &Path, limit: Option<u64>) -> Result<Value> {
    create_backup(data, out, limit, false).await
}

pub(crate) async fn create_backup(
    data: &Path,
    out: &Path,
    limit: Option<u64>,
    linked: bool,
) -> Result<Value> {
    let _lock = lock_data(data)?;
    rotation_complete(data)?;
    if linked {
        ensure!(
            smelter_db::check_directory(data, true).await?,
            "PSina linked catalogue required"
        );
    } else {
        preflight(data).await?;
    }
    let tmp = stage(data, out)?;
    let copy = tmp.path().join("data");
    fs::create_dir(&copy)?;
    // Include the cold WAL. Checkpoint only the isolated copy. The source may
    // have been stopped by a crash and must not be changed by this command.
    let budget = limit.unwrap_or(u64::MAX);
    walk(data, Some(&copy), budget, true)?;
    let mut db = database(&copy, linked).await?;
    let schema: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut db)
        .await?;
    // Drop only interrupted uploads in the private copy, never in the source.
    super::artifacts::ingest::recover(&mut db, &copy.join("artifacts"), None).await?;
    if linked {
        // A raw copy of the snapshot must never start as a second installation.
        let mut tx = db.begin().await?;
        let state = smelter_db::catalogue(&mut tx).await?;
        ensure!(state.settled, "PSina reconciliation required before backup");
        let id = super::psina::mode_control::recover(&mut tx).await?;
        revoke_workers(&mut tx).await?;
        journal(&mut tx, "backup", json!({"snapshot_id":id,"schema":schema})).await?;
        tx.commit().await?;
    }
    let busy: i64 = sqlx::query_scalar("PRAGMA wal_checkpoint(TRUNCATE)")
        .fetch_one(&mut db)
        .await?;
    ensure!(busy == 0, "SQLite checkpoint busy");
    db.close().await?;
    File::options()
        .write(true)
        .open(copy.join("smelter.db"))?
        .sync_all()?;
    let files = walk(&copy, None, budget, false)?;
    validate(&copy, &files, linked).await?;
    quarantine_plan(&copy).context("backup: check configuration layout")?;
    let body = manifest(&files)?;
    let sha256 = hex::encode(Sha256::digest(&body));
    let bytes = files.values().map(|f| f.size).sum::<u64>();
    ensure!(
        body.len() as u64 <= budget - bytes,
        "backup size limit exceeded"
    );
    let mut file = File::create_new(tmp.path().join("manifest.json"))?;
    file.write_all(&body)?;
    file.sync_all()?;
    drop(file);
    sync_dir(&copy)?;
    activate(tmp, out)?;
    Ok(json!({"sha256":sha256,"bytes":bytes,"files":files.len(),"schema":schema}))
}

// Revoke agent identities without deleting history or breaking run FK links.
pub(super) async fn revoke_workers(db: &mut SqliteConnection) -> Result<(u64, u64)> {
    let enrollments = sqlx::query("DELETE FROM enrollments")
        .execute(&mut *db)
        .await?
        .rows_affected();
    let agents =
        sqlx::query("UPDATE agents SET digest='revoked:' || id WHERE digest NOT LIKE 'revoked:%'")
            .execute(db)
            .await?
            .rows_affected();
    Ok((agents, enrollments))
}

// Role files are replaced individually, never truncated in place.
async fn revoke(data: &Path, restoring: bool, linked: bool) -> Result<Value> {
    let mut db = database(data, linked).await?;
    let mut tx = db.begin().await?;
    let mut stopped = 0;
    let mut checks = 0;
    let mut events = 0;
    if restoring {
        stopped = sqlx::query(
            "UPDATE runs SET status=CASE WHEN status='queued' THEN 'cancelled' ELSE 'lost' END,
            reason='restored backup; verify external effects before retry'
            WHERE status IN ('queued','running','cancelling')",
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if sqlx::query("SELECT 1 FROM sqlite_master WHERE type='table' AND name='check_outbox'")
            .fetch_optional(&mut *tx)
            .await?
            .is_some()
        {
            checks = sqlx::query(
                "UPDATE check_outbox SET phase='superseded' WHERE phase IN ('queued','pending')",
            )
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        if sqlx::query("SELECT 1 FROM sqlite_master WHERE type='table' AND name='event_targets'")
            .fetch_optional(&mut *tx)
            .await?
            .is_some()
        {
            events = sqlx::query(
                "UPDATE event_targets SET skipped=1 WHERE pipeline_id IS NULL AND skipped=0",
            )
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
    }
    let (agents, enrollments) = revoke_workers(&mut tx).await?;
    let recovery_id = if restoring && linked {
        let state = smelter_db::catalogue(&mut tx).await?;
        ensure!(
            state.m10()
                && sqlx::query_scalar::<_, bool>(
                    "SELECT phase='recovery' FROM psina_control WHERE id=1"
                )
                .fetch_one(&mut *tx)
                .await?,
            "require a fenced PSina snapshot"
        );
        let snapshot_id: String = sqlx::query_scalar("SELECT recovery_id FROM psina_control")
            .fetch_one(&mut *tx)
            .await?;
        let id = super::psina::mode_control::recover(&mut tx).await?;
        journal(
            &mut tx,
            "restore",
            json!({"snapshot_id":snapshot_id,"recovery_id":id,"stopped":stopped}),
        )
        .await?;
        Some(id)
    } else {
        None
    };
    if linked {
        journal(
            &mut tx,
            "revoke-access",
            json!({"roles":ROLE_TOKENS.len(),"agents":agents,"invitations":enrollments}),
        )
        .await?;
    }
    let mut staged = vec![];
    for name in ROLE_TOKENS {
        let mut token = NamedTempFile::new_in(data).map_err(temp_error)?;
        token.write_all(secret().as_bytes())?;
        token.as_file().sync_all()?;
        staged.push((token, data.join(name)));
    }
    // Keep serving blocked across crashes between SQLite commit and the
    // final rename. Repeating rotate-tokens safely generates a fresh set.
    let marker = data.join(ROTATING);
    if !marker.try_exists()? {
        File::create_new(&marker)?.sync_all()?;
        sync_dir(data)?;
    }
    tx.commit().await?;
    db.close().await?;
    for (file, path) in staged {
        file.persist(path)
            .context("incomplete rotation: retry before serving")?;
    }
    sync_dir(data)?;
    fs::remove_file(marker)?;
    sync_dir(data)?;
    let mut report = json!({"roles":ROLE_TOKENS.len(),"agents":agents,"enrollments":enrollments,
        "stopped":stopped,"checks":checks,"events":events});
    if let Some(id) = recovery_id {
        report["recovery_id"] = json!(id);
        report["ready"] = json!(false);
    }
    Ok(report)
}

pub(crate) async fn rotate(data: &Path, linked: bool) -> Result<Value> {
    let _lock = lock_data(data)?;
    if linked {
        let state = smelter_db::inspect_directory(data)
            .await?
            .context("missing PSina database")?;
        ensure!(
            state.m10() && state.settled,
            "PSina reconciliation required"
        );
    } else {
        preflight(data).await?;
    }
    revoke(data, false, linked).await
}

#[cfg(test)]
pub(crate) async fn restore(data: &Path, from: &Path, sha256: &str) -> Result<Value> {
    restore_backup(data, from, sha256, false).await
}

pub(crate) async fn restore_backup(
    data: &Path,
    from: &Path,
    sha256: &str,
    linked: bool,
) -> Result<Value> {
    let tmp = stage(from, data).context("restore: prepare destination")?;
    let input = from.join("data");
    ensure!(
        regular(&input)
            .context("restore: inspect payload")?
            .is_dir(),
        "restore: missing backup payload"
    );
    let path = from.join("manifest.json");
    ensure!(
        regular(&path)
            .context("restore: inspect manifest")?
            .is_file(),
        "restore: missing backup manifest"
    );
    let mut hash = Sha256::new();
    let mut manifest_file = File::open(path).context("restore: open manifest")?;
    io::copy(&mut manifest_file, &mut hash).context("restore: read manifest")?;
    drop(manifest_file);
    ensure!(
        hex::encode(hash.finalize()).eq_ignore_ascii_case(sha256),
        "restore: wrong manifest SHA-256"
    );
    walk(&input, Some(tmp.path()), u64::MAX, false).context("restore: copy payload")?;
    let files = walk(tmp.path(), None, u64::MAX, false).context("restore: hash staged files")?;
    ensure!(
        hex::encode(Sha256::digest(manifest(&files)?)).eq_ignore_ascii_case(sha256),
        "restore: backup files differ from manifest"
    );
    validate(tmp.path(), &files, linked)
        .await
        .context("restore: validate database and inventory")?;
    let moves = quarantine_plan(tmp.path()).context("restore: inspect configuration")?;
    let mut disabled = Vec::new();
    let mut disabled_files = BTreeMap::new();
    for (name, target) in moves {
        fs::rename(tmp.path().join(name), tmp.path().join(&target))
            .context("restore: disable external configuration")?;
        disabled.push(name);
        disabled_files.insert(name, target);
    }
    let mut report = revoke(tmp.path(), true, linked)
        .await
        .context("restore: revoke access and pending work")?;
    // Exercise the real migrations before publishing the directory. All
    // pending attempts have already been stopped, so this cannot retry work.
    let store = if linked {
        // Never install the snapshot's server identity on another machine.
        let tls = rcgen::generate_simple_self_signed(vec![
            "localhost".to_owned(),
            "127.0.0.1".to_owned(),
        ])?;
        for (name, pem) in [
            ("key.pem", tls.signing_key.serialize_pem()),
            ("cert.pem", tls.cert.pem()),
        ] {
            let mut file = NamedTempFile::new_in(tmp.path())?;
            file.write_all(pem.as_bytes())?;
            file.as_file().sync_all()?;
            file.persist(tmp.path().join(name))?;
        }
        Store::open_psina(tmp.path()).await
    } else {
        Store::open(tmp.path()).await
    }
    .context("restore: migrate database")?;
    // Re-enabling a catalog must never resurrect permission from a backup.
    // Store::open installs the journal even for backups predating deployments.
    let revoked = super::deployments::restore(&store).await;
    let closed = close_writer(&store.pool).await;
    drop(store);
    revoked.context("restore: revoke pending deployments")?;
    closed.context("restore: close migrated database")?;
    report["disabled"] = json!(disabled);
    report["disabled_files"] = json!(disabled_files);
    activate(tmp, data).context("restore: activate staged directory")?;
    Ok(report)
}

// The final transaction returns the single writer asynchronously. In
// SQLx 0.8 the return task can pass its closed check before pool.close(),
// then enqueue an idle connection after the pool's final drain. Reacquire
// that writer and wait for SQLite shutdown before publishing the directory.
// Store's two lazy read pools are never used by offline migrations.
async fn close_writer(pool: &sqlx::SqlitePool) -> Result<()> {
    pool.acquire().await?.close().await?;
    pool.close().await;
    Ok(())
}

#[cfg(test)]
mod activation_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn restore_initial_schema_without_migrating_source() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = root.path().join("old");
        let copy = root.path().join("backup");
        let restored = root.path().join("new");
        super::super::init(&data, "localhost")?;
        let mut db = SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(data.join("smelter.db"))
                .create_if_missing(true),
        )
        .await?;
        sqlx::raw_sql(include_str!("001_initial.sql"))
            .execute(&mut db)
            .await?;
        sqlx::query(
            "INSERT INTO runs (run_id,job_id,command,created_at,status)
            VALUES('old','job','[]',0,'queued')",
        )
        .execute(&mut db)
        .await?;
        db.close().await?;
        fs::write(data.join("extensions.json"), "{}")?;
        fs::write(data.join("extensions.lock"), "")?;
        let info = backup(&data, &copy, None).await?;
        restore(&restored, &copy, info["sha256"].as_str().unwrap()).await?;
        assert!(data.join("extensions.json").exists());
        assert!(!restored.join("extensions.json").exists());
        assert!(!restored.join("extensions.lock").exists());
        assert_eq!(fs::read(restored.join("extensions.json.disabled"))?, b"{}");
        for (dir, version, state) in [(&data, 1, "queued"), (&restored, 9, "cancelled")] {
            let mut db = database(dir, false).await?;
            assert_eq!(
                sqlx::query_scalar::<_, i64>("PRAGMA user_version")
                    .fetch_one(&mut db)
                    .await?,
                version
            );
            assert_eq!(
                sqlx::query_scalar::<_, String>("SELECT status FROM runs WHERE run_id='old'")
                    .fetch_one(&mut db)
                    .await?,
                state
            );
            db.close().await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn interrupting_rotation_keeps_server_locked_until_retry() -> Result<()> {
        let data = tempfile::tempdir()?;
        let dir = data.path();
        super::super::init(dir, "localhost")?;
        Store::open(dir).await?.pool.close().await;
        let reader = dir.join("reader.token");
        fs::remove_file(&reader)?;
        fs::create_dir(&reader)?;
        assert!(rotate(dir, false).await.is_err());
        assert!(rotation_complete(dir).is_err());
        fs::remove_dir(reader)?;
        rotate(dir, false).await?;
        rotation_complete(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn restore_quarantines_pending_events_and_ambiguous_checks() -> Result<()> {
        let data = tempfile::tempdir()?;
        let dir = data.path();
        super::super::init(dir, "localhost")?;
        let store = Store::open(dir).await?;
        sqlx::raw_sql(include_str!("events.sql"))
            .execute(&store.pool)
            .await?;
        sqlx::raw_sql("INSERT INTO event_targets(scope,target) VALUES('test','event');
            INSERT INTO pipelines(pipeline_id,plan,created_at) VALUES('p','{}',1);
            INSERT INTO check_outbox(pipeline_id,publisher,fingerprint,api,target,destination,phase,sending)
            VALUES('p','test','hash','local','{}','test','pending','success');")
            .execute(&store.pool).await?;
        store.pool.close().await;
        let report = revoke(dir, true, false).await?;
        assert_eq!(report["checks"], 1);
        assert_eq!(report["events"], 1);
        let mut db = database(dir, false).await?;
        assert!(
            sqlx::query_scalar::<_, bool>("SELECT skipped FROM event_targets")
                .fetch_one(&mut db)
                .await?
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT phase FROM check_outbox")
                .fetch_one(&mut db)
                .await?,
            "superseded"
        );
        db.close().await?;
        Ok(())
    }
}
