//! A PSina adapter for Smelter 1.2.2 also used user_version=10. That
//! catalogue must never be treated as an ordinary accelerator database.
use super::snapshot;
use anyhow::{Result, ensure};
use sqlx::{Connection, SqliteConnection};
use std::{fmt, path::Path};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Standalone,
    LinkedStandalone,
    Pilot,
    Managed,
}

pub struct Catalogue {
    pub schema: i64,
    pub mode: Mode,
    /// False while a coordinated transition or restored installation needs a snapshot.
    pub settled: bool,
}

impl Catalogue {
    pub fn base_schema(&self) -> i64 {
        if self.m10() {
            return self.schema - 2000;
        }
        match self.mode {
            Mode::Pilot | Mode::Managed => self.schema - 1000,
            _ => self.schema,
        }
    }

    pub fn m10(&self) -> bool {
        matches!(self.schema, 2009 | 2010)
    }

    fn allow_open(&self, bridge: bool) -> Result<bool> {
        ensure!(
            bridge || (self.settled && !matches!(self.mode, Mode::Pilot | Mode::Managed)),
            "PSina managed data requires psina-stdio"
        );
        Ok(self.mode != Mode::Standalone)
    }
}

#[derive(Debug)]
pub struct LegacyPsina(pub i64);
impl std::error::Error for LegacyPsina {}
impl fmt::Display for LegacyPsina {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("legacy PSina catalogue; use the matching adapter and coordinate migration")
    }
}

#[derive(Debug)]
pub struct MaintenanceDenied;
impl std::error::Error for MaintenanceDenied {}
impl fmt::Display for MaintenanceDenied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PSina data requires coordinated maintenance; do not switch versions or edit the database")
    }
}

async fn markers(db: &mut SqliteConnection) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT name FROM sqlite_schema WHERE lower(name) GLOB 'psina_*' ORDER BY name",
    )
    .fetch_all(db)
    .await?)
}

/// Generic maintenance tools lack the PSina recovery and revocation protocol.
pub async fn ensure_unlinked(db: &mut SqliteConnection) -> Result<()> {
    ensure!(markers(db).await?.is_empty(), MaintenanceDenied);
    Ok(())
}

/// Validate the state and the physical schema fence together. Even the bridge
/// must not upgrade a legacy adapter's schema 10 (or its standalone schema 9).
pub async fn check_open(db: &mut SqliteConnection, bridge: bool) -> Result<bool> {
    catalogue(db).await?.allow_open(bridge)
}

pub async fn catalogue(db: &mut SqliteConnection) -> Result<Catalogue> {
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut *db)
        .await?;
    let mode = mode(db, version).await?;
    if version != 0 {
        super::check_core(db).await?;
    }
    let settled = if matches!(version, 2009 | 2010) {
        type Control = (i64, String, i64, i64, i64, Option<String>, String);
        let rows: Vec<Control> = sqlx::query_as(
            "SELECT id,phase,ready,generation,sequence,recovery_id,target FROM psina_control LIMIT 2"
        ).fetch_all(&mut *db).await?;
        let [(1, phase, ready, generation, sequence, recovery, target)] = rows.as_slice() else {
            anyhow::bail!("invalid PSina transition record")
        };
        ensure!(
            matches!(
                phase.as_str(),
                "prepared" | "committed" | "applied" | "recovery"
            ) && matches!(*ready, 0 | 1)
                && (*ready == 0 || phase == "applied")
                && *generation >= 0
                && *sequence >= 0
                && (phase == "recovery") == recovery.is_some()
                && matches!(target.as_str(), "standalone" | "pilot" | "managed"),
            "inconsistent PSina transition"
        );
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM psina_control c JOIN psina_state s USING(id)
              JOIN m10_mode_log l ON l.inventory_id=coalesce(c.recovery_id,c.inventory_id) AND l.phase=c.phase
              WHERE l.operation=(SELECT max(operation) FROM m10_mode_log)
              AND length(s.installation)>0 AND (c.phase='prepared' OR c.target=s.mode)
              AND json_valid(l.report) AND c.sequence>=l.sequence AND c.generation>=l.generation
              AND (c.phase='recovery' OR (length(c.inventory_id)>0 AND length(c.proof_hash)=64 AND length(c.report_hash)=64)))"
        ).fetch_one(&mut *db).await?;
        ensure!(valid, "inconsistent PSina transition metadata");
        sqlx::query("SELECT inventory_id,generation,sequence,phase,proof_hash,report FROM m10_mode_log LIMIT 0")
            .execute(&mut *db).await?;
        sqlx::query("SELECT id,action,evidence,recorded_at FROM m10_maintenance LIMIT 0")
            .execute(&mut *db)
            .await?;
        phase == "applied" && *ready == 1
    } else {
        true
    };
    Ok(Catalogue {
        schema: version,
        mode,
        settled,
    })
}

async fn mode(db: &mut SqliteConnection, version: i64) -> Result<Mode> {
    let names = markers(db).await?;
    let m10 = matches!(version, 2009 | 2010);
    if !m10 {
        ensure!(
            !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='m10_mode_log')"
            )
            .fetch_one(&mut *db)
            .await?,
            "inconsistent PSina journal and physical schema"
        );
    }
    if names.is_empty() {
        ensure!(
            (0..=10).contains(&version),
            "unsupported server schema {version}"
        );
        return Ok(Mode::Standalone);
    }
    if matches!(version, 9 | 10) && names == ["psina_jobs", "psina_links", "psina_state"] {
        return Err(LegacyPsina(version).into());
    }
    let expected: &[&str] = if m10 {
        &[
            "psina_control",
            "psina_jobs",
            "psina_links",
            "psina_meta",
            "psina_state",
        ]
    } else {
        &["psina_jobs", "psina_links", "psina_meta", "psina_state"]
    };
    ensure!(
        names == expected
            && sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name GLOB 'psina_*'"
            )
            .fetch_one(&mut *db)
            .await?
                == expected.len() as i64,
        "unsupported PSina catalogue; legacy or incomplete adapter data"
    );
    let valid: bool = sqlx::query_scalar(
        "SELECT count(*)=1 AND count(*) FILTER(WHERE id=1 AND format=1)=1 FROM psina_meta",
    )
    .fetch_one(&mut *db)
    .await?;
    ensure!(valid, "unsupported PSina data format");
    // Validate the columns consumed by F14 before opening any writers. A
    // partial database must not get past the guard just by naming its tables.
    sqlx::query("SELECT installation,local_id,subject,project FROM psina_links LIMIT 0")
        .execute(&mut *db)
        .await?;
    sqlx::query("SELECT request_id,fingerprint,actor,pipeline_id FROM psina_jobs LIMIT 0")
        .execute(&mut *db)
        .await?;
    let rows = sqlx::query_as::<_, (i64, String, Option<String>, bool)>(
        "SELECT id,mode,installation,
         json_type(pilot)='array' AND (json_array_length(pilot)>0)=(mode='pilot')
         FROM psina_state LIMIT 2",
    )
    .fetch_all(&mut *db)
    .await?;
    let [(1, mode, site, true)] = rows.as_slice() else {
        anyhow::bail!("invalid PSina state");
    };
    match (mode.as_str(), version) {
        ("standalone", 9 | 10 | 2009 | 2010) => Ok(Mode::LinkedStandalone),
        ("pilot" | "managed", 1009 | 1010 | 2009 | 2010) => {
            ensure!(
                site.as_deref().is_some_and(|s| !s.is_empty()),
                "missing PSina installation"
            );
            Ok(if mode == "pilot" {
                Mode::Pilot
            } else {
                Mode::Managed
            })
        }
        _ => anyhow::bail!("inconsistent PSina state and server schema"),
    }
}

/// The caller holds the service lock. Inspect a private WAL copy before the
/// writer can checkpoint a rejected database or perform restart recovery.
pub async fn check_directory(dir: &Path, bridge: bool) -> Result<bool> {
    match inspect_directory(dir).await? {
        Some(state) => state.allow_open(bridge),
        None => Ok(false),
    }
}

pub async fn inspect_directory(dir: &Path) -> Result<Option<Catalogue>> {
    let path = dir.join("smelter.db");
    let wal = dir.join("smelter.db-wal");
    if !path.try_exists()? && !wal.try_exists()? {
        return Ok(None);
    }
    let (mut db, _stage) = snapshot(&path, &wal).await?;
    let result = catalogue(&mut db).await;
    db.close().await?;
    result.map(Some)
}

/// Only after successful bridge preflight, in the transaction creating all
/// three adapter tables. Reopening must never repair missing/unknown metadata.
pub async fn init_psina(db: &mut SqliteConnection) -> Result<()> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS psina_meta(
           id INTEGER PRIMARY KEY CHECK(id=1), format INTEGER NOT NULL CHECK(format=1));
         INSERT OR IGNORE INTO psina_meta(id,format) VALUES(1,1);",
    )
    .execute(&mut *db)
    .await?;
    ensure!(check_open(db, true).await?, "missing PSina state");
    Ok(())
}

/// Called immediately after updating psina_state in the same transaction.
/// A change of access mode never loses the previous UBA compatibility floor.
pub async fn switch_mode(db: &mut SqliteConnection, managed: bool) -> Result<()> {
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut *db)
        .await?;
    let pragma = match (version, managed) {
        (9 | 1009, false) => "PRAGMA user_version=9",
        (10 | 1010, false) => "PRAGMA user_version=10",
        (9 | 1009, true) => "PRAGMA user_version=1009",
        (10 | 1010, true) => "PRAGMA user_version=1010",
        (2009 | 2010, _) => return check_open(db, true).await.map(|_| ()),
        _ => anyhow::bail!("unsupported PSina schema {version}"),
    };
    sqlx::query(pragma).execute(&mut *db).await?;
    ensure!(check_open(db, true).await?, "missing PSina state");
    Ok(())
}
