//! Offline preflight. Never start the normal server, run a dependency, resolve
//! a source or print provider errors, command lines, paths or credential values.
use super::{ROLE_TOKENS, operations, projects};
use anyhow::{Context, Result, ensure};
use axum_server::tls_rustls::RustlsConfig;
use rustls::{
    RootCertStore,
    client::{WebPkiServerVerifier, danger::ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject},
};
use serde::Serialize;
use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};
use std::{
    collections::HashSet,
    env, fs,
    io::ErrorKind,
    net::{SocketAddr, TcpListener},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, PartialEq, clap::ValueEnum)]
enum Tool {
    Git,
    Lode,
    Docker,
}

#[derive(clap::Args)]
pub(crate) struct Options {
    /// Check this bind address. Stop the server before running doctor.
    #[arg(long, default_value = "127.0.0.1:7443")]
    listen: SocketAddr,
    /// Expected certificate DNS name or IP. Defaults to localhost.
    #[arg(long, default_value = "localhost")]
    host: String,
    /// Require this executable on PATH. Repeat for multiple tools.
    #[arg(long, value_enum)]
    require: Vec<Tool>,
    /// Require an SDK executable by name or full path. Repeat as needed.
    #[arg(long, value_name = "EXECUTABLE")]
    sdk: Vec<PathBuf>,
}

#[derive(Serialize)]
struct Check {
    name: String,
    ok: bool,
    code: &'static str,
    message: &'static str,
}

impl Check {
    fn new(name: &str, ok: bool, code: &'static str, message: &'static str) -> Self {
        Self {
            name: name.into(),
            ok,
            code,
            message,
        }
    }

    fn result(name: &str, ok: bool, code: &'static str, message: &'static str) -> Self {
        if ok {
            Self::new(name, true, "ok", "OK")
        } else {
            Self::new(name, false, code, message)
        }
    }
}

fn credentials(dir: &Path) -> Result<()> {
    operations::rotation_complete(dir)?;
    let mut keys = HashSet::new();
    for file in ROLE_TOKENS {
        let path = dir.join(file);
        // Earlier installations generate missing non-admin roles on startup.
        if file != "admin.token" && !path.try_exists()? {
            continue;
        }
        let value = fs::read_to_string(path)?;
        let value = value.trim();
        ensure!(
            value.len() >= 32 && keys.insert(value.to_owned()),
            "invalid credentials"
        );
    }
    Ok(())
}

async fn certificate(dir: &Path, host: &str) -> Result<()> {
    let path = dir.join("cert.pem");
    RustlsConfig::from_pem_file(&path, dir.join("key.pem")).await?;
    let pem = fs::read(path)?;
    let chain = CertificateDer::pem_slice_iter(&pem).collect::<Result<Vec<_>, _>>()?;
    let mut roots = RootCertStore::empty();
    roots.add(chain.last().context("missing certificate")?.clone())?;
    #[expect(deprecated, reason = "Use the same ring provider as the agent")]
    let provider = rustls::crypto::ring::default_provider();
    let verifier =
        WebPkiServerVerifier::builder_with_provider(roots.into(), provider.into()).build()?;
    verifier.verify_server_cert(
        &chain[0],
        &chain[1..],
        &ServerName::try_from(host)?,
        &[],
        UnixTime::now(),
    )?;
    Ok(())
}

async fn schema(path: &Path, wal: &Path) -> Result<i64> {
    // A read-only SQLite connection can still create -wal and -shm. Immutable
    // mode ignores pending WAL pages, so replay those on a private copy only.
    let staging;
    let settings = SqliteConnectOptions::new().read_only(true);
    let settings = if wal.try_exists()? && wal.metadata()?.len() > 0 {
        staging = tempfile::tempdir()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(staging.path(), fs::Permissions::from_mode(0o700))?;
        }
        let copy = staging.path().join("smelter.db");
        fs::copy(path, &copy)?;
        fs::copy(wal, staging.path().join("smelter.db-wal"))?;
        settings.filename(copy)
    } else {
        settings.filename(path).immutable(true)
    };
    let mut db = SqliteConnection::connect_with(&settings).await?;
    let version = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut db)
        .await?;
    ensure!((1..=10).contains(&version), "unsupported schema");
    sqlx::query("SELECT run_id,status FROM runs LIMIT 0")
        .execute(&mut db)
        .await?;
    sqlx::query("SELECT id,digest FROM agents LIMIT 0")
        .execute(&mut db)
        .await?;
    db.close().await?;
    Ok(version)
}

async fn database(dir: &Path) -> Check {
    let path = dir.join("smelter.db");
    if matches!(path.try_exists(), Ok(false)) {
        return Check::new(
            "database",
            true,
            "not_initialized",
            "Database will be created on first start",
        );
    }
    match schema(&path, &dir.join("smelter.db-wal")).await {
        Ok(10) => Check::new("database", true, "ok", "Schema 10 (accelerators enabled)"),
        Ok(9) => Check::new("database", true, "ok", "Schema 9"),
        Ok(_) => Check::new(
            "database",
            true,
            "upgrade",
            "Earlier schema. Back up before starting the server",
        ),
        Err(_) => Check::new(
            "database",
            false,
            "invalid_schema",
            "Cannot read a supported Smelter database schema",
        ),
    }
}

fn executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|f| f.is_file() && f.permissions().mode() & 0o111 != 0)
    }
    #[cfg(windows)]
    {
        match path.extension() {
            Some(ext) => ext.eq_ignore_ascii_case("exe") && path.is_file(),
            None => path.with_extension("exe").is_file(),
        }
    }
}

fn available(program: &Path) -> bool {
    if program.components().count() > 1 {
        return executable(program);
    }
    env::var_os("PATH")
        .is_some_and(|path| env::split_paths(&path).any(|p| executable(&p.join(program))))
}

impl Options {
    pub(crate) async fn run(&self, dir: &Path, json: bool) -> Result<()> {
        let mut checks = vec![];
        let port = match TcpListener::bind(self.listen) {
            Ok(_) => Check::new("listen", true, "ok", "Address available"),
            Err(e) if e.kind() == ErrorKind::AddrInUse => Check::new(
                "listen",
                false,
                "port_in_use",
                "Port already in use. Stop the other listener or change --listen",
            ),
            Err(_) => Check::new(
                "listen",
                false,
                "bind_failed",
                "Cannot bind the requested address",
            ),
        };
        checks.push(port);
        let lock = dir.join("server.lock");
        let guard = fs::OpenOptions::new().read(true).write(true).open(&lock);
        let access = dir.is_dir()
            && fs::read_dir(dir).is_ok()
            && (guard.is_ok() || matches!(&guard,Err(e) if e.kind()==ErrorKind::NotFound))
            && (cfg!(windows) || dir.metadata().is_ok_and(|m| !m.permissions().readonly()));
        checks.push(Check::result(
            "data",
            access,
            "data_unavailable",
            "Cannot access the server directory or lock file. Check --data-dir and permissions",
        ));
        if access {
            let offline = guard
                .as_ref()
                .ok()
                .is_none_or(|file| file.try_lock().is_ok());
            checks.push(Check::result(
                "lock",
                offline,
                "data_in_use",
                "Stop the server before running doctor",
            ));
            if offline {
                checks.push(Check::result(
                    "credentials",
                    credentials(dir).is_ok(),
                    "invalid_credentials",
                    "Check role files and interrupted token rotation",
                ));
                checks.push(Check::result(
                    "certificate",
                    certificate(dir, &self.host).await.is_ok(),
                    "invalid_certificate",
                    "Check cert.pem, key.pem, validity and --host",
                ));
                checks.push(database(dir).await);
                checks.push(match crate::deployment::Catalog::load(dir) {
                    Ok(catalog) if catalog.targets.is_empty() => Check::new(
                        "destinations",
                        true,
                        "not_configured",
                        "Optional delivery catalog not configured",
                    ),
                    result => Check::result(
                        "destinations",
                        result.is_ok(),
                        "invalid_destinations",
                        "Check destinations.json and use deploy check and export on the publisher",
                    ),
                });
                checks.push(
                    if matches!(dir.join("projects.json").try_exists(), Ok(false)) {
                        Check::new(
                            "projects",
                            true,
                            "not_configured",
                            "Optional project registry not configured",
                        )
                    } else {
                        Check::result(
                            "projects",
                            projects::valid_registry(dir),
                            "invalid_projects",
                            "Run check-projects for local project diagnostics",
                        )
                    },
                );
            }
        }
        for (tool, name) in [
            (Tool::Git, "git"),
            (Tool::Lode, "lode"),
            (Tool::Docker, "docker"),
        ] {
            let found = available(Path::new(name));
            let check = if !found && !self.require.contains(&tool) {
                Check::new(
                    name,
                    true,
                    "optional_missing",
                    "Optional executable not found on PATH",
                )
            } else {
                Check::result(
                    name,
                    found,
                    "missing_tool",
                    "Required executable not found on PATH",
                )
            };
            checks.push(check);
        }
        for (i, sdk) in self.sdk.iter().enumerate() {
            checks.push(Check::result(
                &format!("sdk[{}]", i + 1),
                available(sdk),
                "missing_sdk",
                "Required SDK executable not found",
            ));
        }
        let ok = checks.iter().all(|c| c.ok);
        if json {
            println!(
                "{}",
                serde_json::json!({"version":1,"ok":ok,"checks":checks})
            );
        } else {
            for c in checks {
                println!(
                    "{}  {}  {}",
                    if c.ok { "OK" } else { "FAIL" },
                    c.name,
                    c.message
                );
            }
        }
        ensure!(ok, "server preflight failed");
        Ok(())
    }
}
