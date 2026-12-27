//! Explicit offline reconciliation for blobs predating the upload journal.
use super::{lock_data, regular, rotation_complete};
use crate::server::artifacts::READABLE;
use crate::server::artifacts::ingest::digest_name;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Connection;
use std::{collections::BTreeMap, fs, io, path::Path};

fn verified(path: &Path, hash: &str) -> Result<u64> {
    ensure!(regular(path)?.is_file(), "not a regular file");
    let mut digest = Sha256::new();
    let bytes = io::copy(&mut fs::File::open(path)?, &mut digest)?;
    ensure!(
        hex::encode(digest.finalize()) == hash,
        "artifact hash mismatch"
    );
    Ok(bytes)
}

pub(crate) async fn audit_artifacts(
    data: &Path,
    apply: bool,
    expected: Option<&str>,
    linked: bool,
) -> Result<Value> {
    ensure!(regular(data)?.is_dir(), "expected server directory");
    let _guard = lock_data(data)?;
    rotation_complete(data)?;
    let path = data.join("smelter.db");
    let wal = data.join("smelter.db-wal");
    ensure!(regular(&path)?.is_file(), "invalid database");
    if wal.try_exists()? {
        ensure!(regular(&wal)?.is_file(), "invalid WAL");
    }
    let (mut db, _staging) = smelter_db::snapshot(&path, &wal).await?;
    let rows = async {
        if linked {
            let state = smelter_db::catalogue(&mut db).await?;
            ensure!(state.m10() && state.settled, "PSina reconciliation required");
            if apply {
                let pending: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM deployment_log WHERE status IN ('queued','pending')
                     AND seq IN (SELECT max(seq) FROM deployment_events GROUP BY project,target))"
                ).fetch_one(&mut db).await?;
                ensure!(!pending, "delivery in progress");
                let managed: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='m10_delivery')"
                ).fetch_one(&mut db).await?;
                if managed {
                    let pending: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM m10_delivery WHERE phase IN ('preparing','sending','uncertain'))"
                    ).fetch_one(&mut db).await?;
                    ensure!(!pending, "delivery reconciliation required");
                }
            }
        } else {
            smelter_db::ensure_unlinked(&mut db).await?;
            let version: i64 = sqlx::query_scalar("PRAGMA user_version")
                .fetch_one(&mut db)
                .await?;
            ensure!((9..=10).contains(&version), "unsupported server schema");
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
        // Historical automatic packages may already have been pruned by
        // channel cleanup. Missing live or manual links indicate damage.
        ensure!(
            !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM channel_history
                   WHERE (active OR action IN ('assign','rollback')) AND NOT available)"
            )
            .fetch_one(&mut db)
            .await?,
            "missing channel artifact reference"
        );
        // A shared hash is protected as long as any reference exists. Count
        // storage once even if multiple attempts failed after the same PUT.
        let rows: Vec<(String, i64, i64, i64, i64)> = sqlx::query_as(&format!(
            "SELECT a.sha256,min(a.size),max(a.size),count(*),
                    sum(CASE WHEN {READABLE} THEN 1 ELSE 0 END)
                 FROM artifacts a LEFT JOIN runs r
                    ON a.run_id=r.run_id AND a.attempt_id=r.attempt_id
                 LEFT JOIN game_reports g ON g.run_id=r.run_id AND g.attempt_id=r.attempt_id
                 GROUP BY a.sha256"
        ))
        .fetch_all(&mut db)
        .await?;
        Ok::<_, anyhow::Error>(rows)
    }
    .await;
    db.close().await?;
    drop(_staging);
    let dir = data.join("artifacts");
    let mut refs = BTreeMap::new();
    let mut hidden_refs = 0i64;
    let mut hidden_files = 0usize;
    let mut hidden_bytes = 0u64;
    for (hash, min, max, total, readable) in rows? {
        ensure!(
            digest_name(&hash) && min >= 0 && min == max,
            "inconsistent artifact references"
        );
        refs.insert(hash, min as u64);
        hidden_refs += total - readable;
        if readable == 0 {
            hidden_files += 1;
            hidden_bytes = hidden_bytes
                .checked_add(min as u64)
                .context("size overflow")?;
        }
    }
    let mut candidates = BTreeMap::new();
    let mut referenced_bytes = 0u64;
    let mut referenced_files = 0usize;
    let mut skipped = 0usize;
    if dir.try_exists()? {
        ensure!(regular(&dir)?.is_dir(), "invalid artifact directory");
        for item in fs::read_dir(&dir)? {
            let item = item?;
            let name = item.file_name().to_string_lossy().into_owned();
            if !digest_name(&name) {
                skipped += 1;
            } else if let Some(bytes) = refs.remove(&name) {
                let info = regular(&item.path())?;
                ensure!(
                    info.is_file() && info.len() == bytes,
                    "invalid referenced artifact"
                );
                referenced_files += 1;
                referenced_bytes = referenced_bytes
                    .checked_add(bytes)
                    .context("size overflow")?;
            } else if let Ok(bytes) = verified(&item.path(), &name) {
                candidates.insert(name, bytes);
            } else {
                skipped += 1;
            }
        }
    }
    ensure!(refs.is_empty(), "missing referenced artifact");
    let mut digest = Sha256::new();
    digest.update(data.canonicalize()?.as_os_str().as_encoded_bytes());
    digest.update(serde_json::to_vec(&candidates)?);
    let plan = hex::encode(digest.finalize());
    let mut removed = 0;
    if apply {
        ensure!(
            expected == Some(plan.as_str()),
            "artifact storage plan changed; preview again"
        );
        let mut writer = if linked {
            let mut db = super::database(data, true).await?;
            super::journal(
                &mut db,
                "artifact-cleanup-start",
                json!({"plan_id":plan,"candidates":candidates.len()}),
            )
            .await?;
            Some(db)
        } else {
            None
        };
        for (hash, size) in &candidates {
            let path = dir.join(hash);
            ensure!(
                verified(&path, hash)? == *size,
                "candidate changed; preview again"
            );
            fs::remove_file(path)?;
            removed += 1;
        }
        if let Some(mut db) = writer.take() {
            super::journal(
                &mut db,
                "artifact-cleanup-finish",
                json!({"plan_id":plan,"removed":removed}),
            )
            .await?;
            db.close().await?;
        }
    }
    Ok(json!({
        "plan_id":plan, "applied":apply, "removed_files":removed, "skipped_files":skipped,
        "referenced_files":referenced_files, "referenced_bytes":referenced_bytes,
        "unavailable_references":hidden_refs, "unavailable_only_files":hidden_files,
        "unavailable_only_bytes":hidden_bytes,
        "candidate_bytes":candidates.values().sum::<u64>(), "candidates":candidates,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqliteConnectOptions;

    #[tokio::test]
    async fn damaged_channel_or_unverified_blob_is_never_an_orphan() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = root.path();
        let dir = data.join("artifacts");
        fs::create_dir(&dir)?;
        let mut db = sqlx::SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(data.join("smelter.db"))
                .create_if_missing(true),
        )
        .await?;
        sqlx::raw_sql(
            "PRAGMA user_version=9;
             CREATE TABLE channel_history(active INTEGER,action TEXT,available INTEGER);
             CREATE TABLE artifacts(sha256 TEXT,size INTEGER,run_id TEXT,attempt_id TEXT,path TEXT);
             CREATE TABLE runs(run_id TEXT,attempt_id TEXT,status TEXT);
             CREATE TABLE game_reports(run_id TEXT,attempt_id TEXT,report TEXT);
             INSERT INTO channel_history VALUES(0,'assign',0);",
        )
        .execute(&mut db)
        .await?;
        let hash = hex::encode(Sha256::digest("manual"));
        let file = dir.join(&hash);
        fs::write(&file, "manual")?;
        let err = audit_artifacts(data, false, None, false).await.unwrap_err();
        assert!(
            err.to_string()
                .contains("missing channel artifact reference")
        );
        assert!(file.is_file());
        sqlx::query("UPDATE channel_history SET action='auto'")
            .execute(&mut db)
            .await?;
        db.close().await?;
        fs::write(&file, "damaged")?;
        fs::write(dir.join("notes"), "private")?;
        let plan = audit_artifacts(data, false, None, false).await?;
        assert_eq!(plan["skipped_files"], 2);
        assert_eq!(plan["candidate_bytes"], 0);
        let report = audit_artifacts(data, true, plan["plan_id"].as_str(), false).await?;
        assert_eq!(report["removed_files"], 0);
        assert!(file.is_file() && dir.join("notes").is_file());
        Ok(())
    }
}
