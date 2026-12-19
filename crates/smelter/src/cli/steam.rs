//! Dedicated publisher. It never accepts a job, runs game code, or builds a package.
//! A confirmed QA assignment is the authorization to deploy that immutable package.
mod content;
mod valve;

use super::{Api, response};
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

#[derive(Subcommand)]
pub(super) enum Operation {
    /// Download, verify and plan the active QA delivery. No Steam connection.
    Preview,
    /// Publish the active QA assignment once.
    Once {
        #[arg(long)]
        confirm: bool,
    },
    /// Publish new QA assignments until stopped or reconciliation is needed.
    Watch {
        #[arg(long)]
        confirm: bool,
    },
    /// Show the private local deployment journal without credentials.
    History,
    /// Record the outcome after manually checking the target in Steamworks.
    Reconcile {
        assignment: Uuid,
        #[arg(long, conflicts_with = "not_published")]
        build_id: Option<u32>,
        #[arg(long)]
        not_published: bool,
        #[arg(long)]
        confirm: bool,
    },
    /// Verify a clean Steam client installation against the submitted depot.
    Verify {
        assignment: Uuid,
        directory: PathBuf,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    project: String,
    app_id: u32,
    depot_id: u32,
    branch: String,
    private_beta: bool,
    steamcmd: PathBuf,
    filename: Option<String>,
    interval_secs: Option<u64>,
}

use super::deploy::{Delivery, Failure, active};
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Pending,
    Uploaded,
    Restored,
    Reconciled,
    NotPublished,
    Verified,
}

#[derive(Serialize, Deserialize, Clone)]
struct Event {
    timestamp: u64,
    stage: Stage,
    delivery: Delivery,
    files: usize,
    manifest_sha256: String,
    build_id: Option<u32>,
}

#[derive(Serialize, Deserialize)]
struct Ledger {
    server: String,
    project: String,
    app_id: u32,
    depot_id: u32,
    branch: String,
    events: Vec<Event>,
}

impl Ledger {
    fn matches(&self, c: &Config) -> bool {
        self.project == c.project
            && self.app_id == c.app_id
            && self.depot_id == c.depot_id
            && self.branch == c.branch
    }

    fn open(dir: &Path, server: &str, c: &Config) -> Result<Self> {
        let path = dir.join("steam-ledger.json");
        if !path.try_exists()? {
            return Ok(Self {
                server: server.into(),
                project: c.project.clone(),
                app_id: c.app_id,
                depot_id: c.depot_id,
                branch: c.branch.clone(),
                events: vec![],
            });
        }
        let ledger: Self = serde_json::from_slice(&fs::read(path)?)?;
        ensure!(
            ledger.server == server && ledger.matches(c),
            "publisher directory belongs to another destination"
        );
        Ok(ledger)
    }

    fn record(&mut self, dir: &Path, mut event: Event) -> Result<()> {
        event.timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        self.events.push(event);
        let mut stage = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut stage, &self)?;
        stage.flush()?;
        stage.as_file().sync_all()?;
        stage.persist(dir.join("steam-ledger.json"))?;
        #[cfg(unix)]
        fs::File::open(dir)?.sync_all()?;
        Ok(())
    }

    fn pending(&self) -> Option<&Event> {
        self.events
            .last()
            .filter(|e| matches!(e.stage, Stage::Pending))
    }

    fn known(&self, id: &str) -> Option<&Event> {
        self.events.iter().rev().find(|e| {
            e.delivery.id == id && e.build_id.is_some() && !matches!(e.stage, Stage::Pending)
        })
    }

    fn reconcile(&mut self, dir: &Path, id: Uuid, build: Option<u32>, absent: bool) -> Result<()> {
        let mut event = self.pending().context("nothing pending")?.clone();
        ensure!(
            event.delivery.id == id.to_string(),
            "wrong pending assignment"
        );
        ensure!(
            build.is_some() != absent && build != Some(0),
            "specify --build-id or --not-published after checking Steamworks"
        );
        if let Some(actual) = build {
            ensure!(
                event.build_id.is_none_or(|previous| previous == actual),
                "wrong rollback BuildID"
            );
            ensure!(
                !self
                    .events
                    .iter()
                    .any(|e| e.build_id == build && e.manifest_sha256 != event.manifest_sha256),
                "BuildID already belongs to different content"
            );
        }
        event.stage = if absent {
            Stage::NotPublished
        } else {
            Stage::Reconciled
        };
        event.build_id = build;
        self.record(dir, event)
    }
}

async fn publish(
    api: &Api,
    publisher: &Path,
    dir: &Path,
    c: &Config,
    ledger: &mut Ledger,
    preview: bool,
    approval: Option<&super::deploy::Approval<'_>>,
) -> Result<Value> {
    let Some(d) = active(api, &c.project).await? else {
        ensure!(approval.is_none(), "assignment changed");
        return Ok(json!({"status":"no_assignment"}));
    };
    if let Some(grant) = approval {
        ensure!(
            d.id == grant.id() && Some(&d.sha256) == grant.snapshot.sha256.as_ref(),
            "assignment changed"
        );
    }
    if !preview && let Some(event) = ledger.known(&d.id) {
        if let Some(grant) = approval {
            grant.mark_uncertain();
        }
        ensure!(
            event.delivery.sha256 == d.sha256,
            "assignment digest changed"
        );
        return Ok(
            json!({"status":"already_published","assignment":d.id,"build_id":event.build_id}),
        );
    }
    let stage = tempfile::Builder::new()
        .prefix("staging-")
        .tempdir_in(dir)?;
    let package = stage.path().join("package");
    d.fetch(api, &package)
        .await
        .context(Failure("package_unavailable"))?;
    let sha = &d.sha256;
    let root = stage.path().join("content");
    content::stage(&package, &root, c.filename.as_deref())
        .context(Failure("package_unavailable"))?;
    let (files, manifest_sha256) =
        content::manifest(&root).context(Failure("package_unavailable"))?;
    let old = ledger.events.iter().rev().find(|e| {
        &e.delivery.sha256 == sha && e.build_id.is_some() && !matches!(e.stage, Stage::Pending)
    });
    if let Some(old) = old {
        ensure!(
            old.manifest_sha256 == manifest_sha256,
            "previous depot mapping differs"
        );
    }
    let restore = old.and_then(|e| e.build_id);
    let script = valve::vdf(c, &d, preview);
    if preview {
        return Ok(
            json!({"status":"preview","delivery":d,"app_id":c.app_id,"depot_id":c.depot_id,
            "branch":c.branch,"files":files,"manifest_sha256":manifest_sha256,"restore_build_id":restore,"vdf":script}),
        );
    }
    // A rollback is not an implicit re-upload. It requires the original BuildID.
    if d.action == "rollback" && restore.is_none() {
        return Err(anyhow::anyhow!("no known Steam BuildID for this rollback")
            .context(Failure("steam_configuration")));
    }
    fs::create_dir(stage.path().join("output"))?;
    fs::write(stage.path().join("app.vdf"), script)?;
    let transport = valve::Transport::prepare(c, publisher, dir, stage.path(), restore)
        .context(Failure("steam_configuration"))?;
    ensure!(
        active(api, &c.project).await?.as_ref() == Some(&d),
        "assignment changed while staging"
    );
    if let Some(grant) = approval {
        grant.start_effect(api).await?;
    } else {
        legacy_allowed(api, dir, &c.project).await?;
    }
    let mut event = Event {
        timestamp: 0,
        delivery: d,
        files,
        manifest_sha256,
        stage: Stage::Pending,
        build_id: restore,
    };
    // A crash, ambiguous reply, timeout or lost network leaves a durable stop.
    ledger.record(dir, event.clone())?;
    let build = transport.publish(c).await.map_err(|_| {
        anyhow::anyhow!("uncertain Steam result. Check Steamworks and reconcile before retrying")
    })?;
    ensure!(
        !ledger
            .events
            .iter()
            .any(|e| e.build_id == Some(build) && e.manifest_sha256 != event.manifest_sha256),
        "conflicting Steam BuildID. Reconcile before retrying"
    );
    event.build_id = Some(build);
    event.stage = if restore.is_some() {
        Stage::Restored
    } else {
        Stage::Uploaded
    };
    ledger.record(dir, event.clone())?;
    Ok(serde_json::to_value(event)?)
}

pub(super) async fn execute(api: &Api, dir: &Path, op: Operation) -> Result<()> {
    let access: Value = response(api.get("access")).await?;
    ensure!(
        matches!(access["role"].as_str(), Some("publisher" | "admin")),
        "Steam requires a publisher token"
    );
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("publisher.lock"))?;
    lock.try_lock().context("publisher already running")?;
    let c = read_config(dir)?;
    let delay = c.interval_secs.unwrap_or(60);
    let mut ledger = Ledger::open(dir, &api.base, &c)?;
    match op {
        Operation::History => println!("{}", serde_json::to_string(&ledger)?),
        Operation::Reconcile {
            assignment,
            build_id,
            not_published,
            confirm,
        } => {
            ensure!(confirm, "reconcile requires --confirm");
            ledger.reconcile(dir, assignment, build_id, not_published)?;
            println!(
                "{}",
                json!({"status":"reconciled","assignment":assignment.to_string(),"build_id":build_id})
            );
        }
        Operation::Verify {
            assignment,
            directory,
        } => {
            let event =
                verify_install(&mut ledger, dir, &assignment.to_string(), &directory, None)?;
            println!("{}", serde_json::to_string(&event)?);
        }
        Operation::Preview => println!(
            "{}",
            publish(api, dir, dir, &c, &mut ledger, true, None).await?
        ),
        Operation::Once { confirm } | Operation::Watch { confirm } => {
            ensure!(confirm, "live Steam publishing requires --confirm");
            ensure!(
                ledger.pending().is_none(),
                "reconcile the pending Steam operation first"
            );
            loop {
                legacy_allowed(api, dir, &c.project).await?;
                println!(
                    "{}",
                    publish(api, dir, dir, &c, &mut ledger, false, None).await?
                );
                if matches!(op, Operation::Once { .. }) {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(delay)).await;
            }
        }
    }
    Ok(())
}

fn read_config(dir: &Path) -> Result<Config> {
    let c: Config = serde_json::from_slice(
        &fs::read(dir.join("steam.json")).context("missing local steam.json")?,
    )
    .map_err(|_| anyhow::anyhow!("invalid steam.json"))?;
    let delay = c.interval_secs.unwrap_or(60);
    ensure!(
        c.branch == "qa"
            && c.private_beta
            && c.app_id > 0
            && c.depot_id > 0
            && crate::config::identifier(&c.project)
            && (10..=86400).contains(&delay),
        "only a private qa branch and valid app, depot and project are supported"
    );
    ensure!(
        c.filename
            .as_deref()
            .is_none_or(|name| content::valid(name) && !name.contains('/')),
        "invalid depot filename"
    );
    Ok(c)
}
fn verify_install(
    ledger: &mut Ledger,
    dir: &Path,
    id: &str,
    directory: &Path,
    expected_build: Option<&str>,
) -> Result<Event> {
    ensure!(
        ledger.pending().is_none(),
        "reconcile the pending Steam operation first"
    );
    let mut event = ledger
        .known(id)
        .context("unknown Steam assignment")?
        .clone();
    if let Some(expected) = expected_build {
        ensure!(
            event.build_id.is_some_and(|id| id.to_string() == expected),
            "Steam BuildID mismatch"
        );
    }
    let (n, digest) = content::manifest(directory)?;
    ensure!(
        n == event.files && digest == event.manifest_sha256,
        "installed depot differs from the verified package"
    );
    if !matches!(event.stage, Stage::Verified) {
        event.stage = Stage::Verified;
        ledger.record(dir, event.clone())?;
    }
    Ok(event)
}

async fn legacy_allowed(api: &Api, dir: &Path, project: &str) -> Result<()> {
    ensure!(
        !dir.join("deploy.json").try_exists()?,
        "multi-target configuration present; use deploy once or watch"
    );
    let r = api
        .get("deployments")
        .query(&[("project", project)])
        .send()
        .await?;
    if r.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(());
    } // pre-extension server
    let snapshot: crate::deployment::Snapshot = r.error_for_status()?.json().await?;
    ensure!(
        snapshot.targets.is_empty(),
        "project requires explicit target approval"
    );
    Ok(())
}

pub(super) fn profile(dir: &Path, project: &str) -> Result<(Config, String)> {
    let config = read_config(dir)?;
    ensure!(config.project == project, "Steam project mismatch");
    let label = crate::deployment::steam_destination(config.app_id, config.depot_id);
    Ok((config, label))
}

pub(super) struct Adapter {
    pub root: PathBuf,
    pub dir: PathBuf,
    pub config: Config,
}
impl Adapter {
    /// Validate upload prerequisites without executing a program or modifying the journal.
    pub fn check(&self) -> Result<Option<&'static str>, &'static str> {
        if !valve::executable_available(&self.config.steamcmd) {
            return Err("steam_executable_unavailable");
        }
        valve::upload_user(&self.root, &self.dir).map_err(|_| "steam_user_invalid")?;
        let file = self.dir.join("steam-ledger.json");
        if file.try_exists().map_err(|_| "steam_ledger_invalid")? {
            let bytes = fs::read(file).map_err(|_| "steam_ledger_invalid")?;
            let ledger: Ledger =
                serde_json::from_slice(&bytes).map_err(|_| "steam_ledger_invalid")?;
            if !ledger.matches(&self.config) {
                return Err("steam_ledger_mismatch");
            }
            if ledger.pending().is_some() {
                return Err("steam_pending");
            }
        }
        if !self
            .dir
            .join("steam-web.token")
            .try_exists()
            .map_err(|_| "steam_key_invalid")?
        {
            return Ok(Some("steam_restore_not_configured"));
        }
        valve::restore_key(&self.root, &self.dir).map_err(|_| "steam_key_invalid")?;
        Ok(None)
    }

    fn open(&self, api: &Api) -> Result<Ledger> {
        let ledger = Ledger::open(&self.dir, &api.base, &self.config)?;
        let file = self.dir.join("steam-ledger.json");
        let backup = self.dir.join("steam-ledger.before-deploy.json");
        if file.is_file() && !backup.try_exists()? {
            let mut temp = tempfile::NamedTempFile::new_in(&self.dir)?;
            temp.write_all(&fs::read(file)?)?;
            temp.as_file().sync_all()?;
            temp.persist_noclobber(backup)?;
        }
        Ok(ledger)
    }
    pub async fn run(
        &self,
        api: &Api,
        grant: &super::deploy::Approval<'_>,
        preview: bool,
    ) -> Result<Value> {
        let mut ledger = self.open(api).context(Failure("steam_configuration"))?;
        if ledger.pending().is_some() {
            grant.mark_uncertain();
            return Err(anyhow::anyhow!("reconcile pending Steam operation first")
                .context(Failure("steam_pending")));
        }
        let output = publish(
            api,
            &self.root,
            &self.dir,
            &self.config,
            &mut ledger,
            preview,
            Some(grant),
        )
        .await?;
        if preview {
            return Ok(
                json!({"files":output["files"],"restore_build_id":output["restore_build_id"]}),
            );
        }
        outcome(&ledger, grant.id())
    }
    pub fn reconcile(
        &self,
        api: &Api,
        id: &str,
        remote: Option<&str>,
        absent: bool,
    ) -> Result<Value> {
        let mut ledger = self.open(api)?;
        if let Some(remote) = remote {
            ensure!(
                crate::deployment::Provider::Steam.accepts("reconciled", remote, id),
                "expected a positive numeric BuildID"
            );
        }
        if let Some(pending) = ledger.pending() {
            ensure!(
                pending.delivery.id == id,
                "resolve the previous Steam assignment first"
            );
            ledger.reconcile(
                &self.dir,
                Uuid::parse_str(id)?,
                remote.map(str::parse).transpose()?,
                absent,
            )?;
        }
        if absent {
            ensure!(ledger.known(id).is_none(), "assignment already published");
            return Ok(json!({"status":"failed"}));
        }
        let status = outcome(&ledger, id)?;
        ensure!(status["remote_id"].as_str() == remote, "remote ID mismatch");
        Ok(status)
    }
    pub fn verify(
        &self,
        api: &Api,
        id: &str,
        directory: &Path,
        expected_build: &str,
    ) -> Result<Value> {
        let mut ledger = self.open(api)?;
        verify_install(&mut ledger, &self.dir, id, directory, Some(expected_build))?;
        outcome(&ledger, id)
    }
}
fn outcome(ledger: &Ledger, id: &str) -> Result<Value> {
    let e = ledger.known(id).context("no recorded Steam upload")?;
    Ok(json!({"status":e.stage,"remote_id":e.build_id.context("missing BuildID")?.to_string()}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verification_checks_the_receipt_and_keeps_a_newer_pending_stop() -> Result<()> {
        let data = tempfile::tempdir()?;
        let depot = tempfile::tempdir()?;
        let file = depot.path().join("version");
        fs::write(&file, b"alpha")?;
        let (files, manifest_sha256) = content::manifest(depot.path())?;
        let mut ledger: Ledger = serde_json::from_value(json!({
            "server":"https://localhost", "project":"test", "app_id":432,"depot_id":433,"branch":"qa",
            "events":[{"stage":"uploaded","timestamp":0,"files":files,"manifest_sha256":manifest_sha256,
                "build_id":872,"delivery":{"id":"a","project":"test","channel":"qa","run_id":"run","attempt_id":"attempt",
                    "sha256":"digest","package":"Tide.zip","size":1,"active":true,"available":true,"action":"assign","actor":"publisher"}}]
        }))?;
        let verify = |ledger: &mut Ledger, build| {
            verify_install(ledger, data.path(), "a", depot.path(), Some(build))
        };
        assert!(verify(&mut ledger, "873").is_err());
        assert_eq!(ledger.events.len(), 1);
        verify(&mut ledger, "872")?;
        verify(&mut ledger, "872")?;
        assert_eq!(ledger.events.len(), 2);
        fs::write(&file, b"changed")?;
        assert!(verify(&mut ledger, "872").is_err());
        fs::write(&file, b"alpha")?;
        let mut pending = ledger.events[0].clone();
        pending.delivery.id = "b".into();
        pending.stage = Stage::Pending;
        pending.build_id = None;
        ledger.record(data.path(), pending)?;
        assert!(verify(&mut ledger, "872").is_err());
        let saved: Ledger =
            serde_json::from_slice(&fs::read(data.path().join("steam-ledger.json"))?)?;
        assert_eq!(saved.pending().unwrap().delivery.id, "b");
        Ok(())
    }
}
