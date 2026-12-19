//! Dedicated publisher with explicit, immutable QA approvals.
pub(super) mod check;
mod history;
mod watch;

use super::{Api, response, steam};
use crate::deployment::{Catalog, Provider, Snapshot, State, Target, fingerprint};
use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use uuid::Uuid;

#[derive(Subcommand)]
pub(super) enum Operation {
    /// Emit the public destinations.json catalog. No network or credentials.
    Export,
    /// Validate local profiles offline. --probe also tests a temporary write and hard link.
    Check {
        #[arg(long)]
        probe: bool,
        #[arg(long)]
        catalog: Option<PathBuf>,
    },
    Status {
        project: String,
    },
    History(history::Query),
    Preview {
        project: String,
    },
    /// Approve exactly the listed targets, assignment, digest and catalog revision.
    Approve {
        project: String,
        assignment: Uuid,
        #[arg(long)]
        sha256: String,
        #[arg(long)]
        revision: String,
        #[arg(long, required = true)]
        target: Vec<String>,
        /// Previous operation from status, TARGET=UUID per retry. Omit for an idle target.
        #[arg(long)]
        expected: Vec<String>,
        /// Reuse this UUID only when resending the identical confirmation.
        #[arg(long)]
        request_id: Option<Uuid>,
        #[arg(long)]
        confirm: bool,
    },
    Once {
        project: String,
        #[arg(long)]
        confirm: bool,
    },
    Watch {
        project: String,
        #[arg(long)]
        confirm: bool,
        #[arg(long,default_value_t=60,value_parser=clap::value_parser!(u64).range(10..=86400))]
        interval_secs: u64,
    },
    /// Resolve a stopped operation only after checking the external destination.
    Reconcile {
        project: String,
        target: String,
        assignment: Uuid,
        /// Operation from status, to prevent reconciling a later retry by mistake.
        #[arg(long)]
        operation: Uuid,
        #[arg(long, conflicts_with = "not_published")]
        remote_id: Option<String>,
        #[arg(long)]
        not_published: bool,
        #[arg(long)]
        confirm: bool,
    },
    Verify {
        project: String,
        target: String,
        assignment: Uuid,
        directory: PathBuf,
        #[arg(long)]
        operation: Option<Uuid>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    version: u8,
    targets: Vec<Local>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Local {
    project: String,
    id: String,
    label: String,
    adapter: SettingsKind,
}
#[derive(Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
enum SettingsKind {
    Folder {
        directory: PathBuf,
    },
    Steam {
        #[serde(default)]
        legacy: bool,
    },
}
enum Adapter {
    Folder(PathBuf),
    Steam(steam::Adapter),
}
struct Route {
    target: Target,
    adapter: Adapter,
}

fn routes(dir: &Path, strict: bool) -> Result<Vec<Route>> {
    let settings: Settings =
        serde_json::from_slice(&fs::read(dir.join("deploy.json")).context("missing deploy.json")?)
            .map_err(|_| anyhow::anyhow!("invalid deploy.json"))?;
    ensure!(settings.version == 1, "unsupported deploy.json version");
    let mut routes = Vec::new();
    let mut ids = std::collections::HashSet::new();
    for spec in settings.targets {
        ensure!(
            crate::config::identifier(&spec.id)
                && spec.id.len() <= 64
                && ids.insert(spec.id.to_ascii_lowercase()),
            "invalid target id"
        );
        match route(dir, spec) {
            Ok(r) => routes.push(r),
            Err(e) if strict => return Err(e),
            // A disconnected share or missing profile must not block other targets.
            Err(_) => continue,
        }
    }
    if strict || !routes.is_empty() {
        catalog(&routes).validate()?;
    }
    Ok(routes)
}
fn route(dir: &Path, spec: Local) -> Result<Route> {
    let (adapter, provider, destination, identity) = match spec.adapter {
        SettingsKind::Folder { directory } => {
            ensure!(
                directory.is_absolute() && directory.is_dir(),
                "folder destination must be an existing absolute directory"
            );
            let path = directory.canonicalize()?;
            ensure!(
                !path.starts_with(dir.canonicalize()?) && !dir.canonicalize()?.starts_with(&path),
                "keep delivery files outside publisher data"
            );
            let identity = fingerprint(&("folder", &path))?;
            (
                Adapter::Folder(path),
                Provider::Folder,
                format!("folder / {}", spec.id),
                identity,
            )
        }
        SettingsKind::Steam { legacy } => {
            let profile = if legacy {
                dir.to_path_buf()
            } else {
                dir.join("targets").join(&spec.id)
            };
            let (config, destination) = steam::profile(&profile, &spec.project)?;
            let identity = fingerprint(&("steam", &config, legacy, &spec.id))?;
            (
                Adapter::Steam(steam::Adapter {
                    root: dir.to_path_buf(),
                    dir: profile,
                    config,
                }),
                Provider::Steam,
                destination,
                identity,
            )
        }
    };
    let target = Target {
        id: spec.id,
        project: spec.project,
        label: spec.label,
        provider,
        destination,
        fingerprint: identity,
        rollback: provider.rollback(),
    };
    Ok(Route { target, adapter })
}
fn catalog(routes: &[Route]) -> Catalog {
    Catalog {
        version: 1,
        targets: routes.iter().map(|r| r.target.clone()).collect(),
    }
}
pub(super) fn export(dir: &Path) -> Result<()> {
    println!(
        "{}",
        serde_json::to_string_pretty(&catalog(&routes(dir, true)?))?
    );
    Ok(())
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub(super) struct Delivery {
    pub(super) id: String,
    pub(super) project: String,
    pub(super) channel: String,
    pub(super) run_id: String,
    pub(super) attempt_id: String,
    pub(super) sha256: String,
    pub(super) package: String,
    pub(super) size: u64,
    pub(super) active: bool,
    pub(super) available: bool,
    pub(super) action: String,
    pub(super) actor: String,
}

pub(super) async fn active(api: &Api, project: &str) -> Result<Option<Delivery>> {
    let mut list: Vec<Delivery> = response(api.get("channels").query(&[
        ("project", project),
        ("channel", "qa"),
        ("active", "true"),
    ]))
    .await?;
    ensure!(list.len() <= 1, "ambiguous QA channel");
    let Some(d) = list.pop() else { return Ok(None) };
    ensure!(
        d.active
            && d.available
            && d.project == project
            && d.channel == "qa"
            && matches!(d.actor.as_str(), "publisher" | "admin")
            && matches!(d.action.as_str(), "assign" | "rollback")
            && d.sha256.len() == 64
            && d.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            && d.size > 0,
        "invalid QA assignment"
    );
    Uuid::parse_str(&d.id)?;
    Uuid::parse_str(&d.run_id)?;
    Uuid::parse_str(&d.attempt_id)?;
    Ok(Some(d))
}

impl Delivery {
    pub(super) async fn fetch(&self, api: &Api, path: &Path) -> Result<()> {
        let (sha, size) = api.fetch(Uuid::parse_str(&self.id)?, path).await?;
        ensure!(
            sha == self.sha256 && size == self.size,
            "QA package does not match assignment"
        );
        Ok(())
    }
}
async fn load(api: &Api, project: &str) -> Result<Snapshot> {
    let snap: Snapshot = api
        .get("deployments")
        .query(&[("project", project)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    ensure!(
        snap.delivery_version == 2,
        "upgrade the server to Smelter 1.0.6 before using deploy"
    );
    Ok(snap)
}
async fn send(api: &Api, params: Value) -> Result<Value> {
    response(api.post("deployments").json(&params)).await
}

#[derive(Debug)]
pub(super) struct Failure(pub &'static str);
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Failure {}

pub(super) struct Approval<'a> {
    uncertain: AtomicBool,
    pub snapshot: &'a Snapshot,
    state: &'a State,
    assignment: &'a str,
}
impl Approval<'_> {
    pub fn mark_uncertain(&self) {
        self.uncertain.store(true, Ordering::Relaxed)
    }
    pub async fn start_effect(&self, api: &Api) -> Result<()> {
        self.transition(api, "start_effect", Value::Null).await?;
        self.mark_uncertain();
        Ok(())
    }
    pub fn id(&self) -> &str {
        self.assignment
    }
    async fn transition(&self, api: &Api, action: &str, outcome: Value) -> Result<()> {
        send(api,json!({"action":action,"project":self.state.target.project,"assignment":self.assignment,
        "revision":self.snapshot.revision,"targets":[self.state.target.id],"operation":self.state.operation,
        "delivery_version":2, "fingerprint":self.state.target.fingerprint,
        "confirm":true,"reason":outcome["reason"],"status":outcome["status"],"remote_id":outcome["remote_id"]})).await?;
        Ok(())
    }
}

fn verify_file(path: &Path, sha: &str) -> Result<()> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        "expected regular delivery file"
    );
    let mut hash = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut hash)?;
    ensure!(
        hex::encode(hash.finalize()) == sha,
        "folder digest mismatch"
    );
    Ok(())
}

async fn folder(api: &Api, path: &Path, grant: &Approval<'_>, preview: bool) -> Result<Value> {
    let d = active(api, &grant.state.target.project)
        .await?
        .context("no QA assignment")?;
    ensure!(
        d.id == grant.id()
            && Some(&d.sha256) == grant.snapshot.sha256.as_ref()
            && d.action == "assign",
        "folder does not support rollback or stale QA"
    );
    let dest = path.join(&d.id);
    if preview {
        return Ok(json!({"size":d.size,"sha256":d.sha256,"exists":dest.try_exists()?}));
    }
    if !dest.try_exists().context(Failure("folder_unavailable"))? {
        let temp = tempfile::Builder::new()
            .prefix(".smelter-")
            .tempdir_in(path)
            .context(Failure("folder_unavailable"))?;
        let file = temp.path().join("package");
        d.fetch(api, &file)
            .await
            .context(Failure("package_unavailable"))?;
        fs::OpenOptions::new().write(true).open(&file)?.sync_all()?;
        grant.start_effect(api).await?;
        // Never replace another publication, even if a different worker raced us.
        fs::hard_link(&file, &dest)?;
        #[cfg(unix)]
        fs::File::open(path)?.sync_all()?;
    }
    grant.mark_uncertain();
    verify_file(&dest, &d.sha256).context(Failure("folder_conflict"))?;
    Ok(json!({"status":"verified","remote_id":d.id}))
}

impl Route {
    async fn run(&self, api: &Api, grant: &Approval<'_>, preview: bool) -> Result<Value> {
        match &self.adapter {
            Adapter::Folder(path) => folder(api, path, grant, preview).await,
            Adapter::Steam(adapter) => adapter.run(api, grant, preview).await,
        }
    }
}

fn lock(dir: &Path) -> Result<fs::File> {
    let f = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("publisher.lock"))?;
    f.try_lock().context("publisher already running")?;
    Ok(f)
}
async fn transfer(route: &Route, grant: &Approval<'_>, api: &Api) -> Result<Value> {
    grant
        .transition(api, "claim", Value::Null)
        .await
        .context(Failure("claim_unconfirmed"))?;
    // The timer never grants a lease or restarts delivery. Dropping this future
    // stops the heartbeat even when a transport is interrupted.
    let mut transfer = Box::pin(route.run(api, grant, false));
    let mut timer = tokio::time::interval(Duration::from_secs(15));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    timer.tick().await;
    let outcome = loop {
        tokio::select! {
            result=&mut transfer=>break result,
            _=timer.tick()=>{
                let _=tokio::time::timeout(Duration::from_secs(3), grant.transition(api,"heartbeat",Value::Null)).await;
            }
        }
    };
    let report = match &outcome {
        Ok(out) => out.clone(),
        Err(e) => {
            let uncertain = grant.uncertain.load(Ordering::Relaxed);
            let default = if uncertain {
                "transport_unknown"
            } else {
                "preparation_failed"
            };
            let code = e.downcast_ref::<Failure>().map_or(default, |f| f.0);
            json!({"status":if uncertain{"pending"}else{"failed"},"reason":code})
        }
    };
    grant
        .transition(api, "report", report.clone())
        .await
        .context(Failure("receipt_unknown"))?;
    Ok(report)
}

async fn deliver(api: &Api, dir: &Path, project: &str, preview: bool) -> Result<bool> {
    let local = routes(dir, false)?;
    let snap = load(api, project).await?;
    ensure!(
        !snap.targets.is_empty(),
        "no destination catalog for this project"
    );
    let mut failures = false;
    let mut results = vec![];
    for state in &snap.targets {
        let id = &state.target.id;
        if !preview && state.status != "queued" {
            if matches!(
                state.status.as_str(),
                "pending" | "failed" | "configuration_changed" | "expired"
            ) {
                failures = true
            }
            results.push(json!({"target":id,"status":state.status}));
            continue;
        }
        let Some(route) = local.iter().find(|r| &r.target.id == id) else {
            results.push(json!({"target":id,"status":"local_profile_unavailable"}));
            failures = true;
            continue;
        };
        if state.target != route.target {
            results.push(json!({"target":id,"status":"configuration_changed"}));
            failures = true;
            continue;
        }
        let Some(assignment) = snap.assignment.as_deref() else {
            continue;
        };
        let grant = Approval {
            uncertain: AtomicBool::new(false),
            snapshot: &snap,
            state,
            assignment,
        };
        let result = if preview {
            Box::pin(route.run(api, &grant, true)).await
        } else {
            transfer(route, &grant, api).await
        };
        match result {
            Ok(out) => {
                if matches!(out["status"].as_str(), Some("pending" | "failed")) {
                    failures = true;
                }
                results.push(json!({"target":id,"result":out}))
            }
            Err(err) => {
                failures = true;
                let code = err
                    .downcast_ref::<Failure>()
                    .map_or("preparation_failed", |f| f.0);
                results.push(json!({"target":id,"status":code,"message":"Read deployment history before taking further action."}));
            }
        }
    }
    ensure!(
        !results.is_empty() || snap.assignment.is_none(),
        "no matching local targets"
    );
    println!("{}", json!({"snapshot":snap,"results":results}));
    Ok(!failures)
}

async fn authorize(api: &Api) -> Result<()> {
    let access: Value = api
        .get("access")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    ensure!(
        matches!(access["role"].as_str(), Some("publisher" | "admin")),
        "publisher role required"
    );
    Ok(())
}

fn expected_operations(
    ids: &[String],
    pairs: &[String],
) -> Result<std::collections::BTreeMap<String, Option<String>>> {
    let mut expected: std::collections::BTreeMap<_, _> =
        ids.iter().map(|id| (id.clone(), None)).collect();
    ensure!(ids.len() == expected.len(), "duplicate target");
    for pair in pairs {
        let (target, operation) = pair
            .split_once('=')
            .context("use --expected TARGET=UUID for a retry")?;
        let slot = expected
            .get_mut(target)
            .context("expected operation for unselected target")?;
        ensure!(slot.is_none(), "duplicate expected operation");
        *slot = Some(Uuid::parse_str(operation)?.to_string());
    }
    Ok(expected)
}

pub(super) async fn execute(api: &Api, dir: &Path, op: Operation) -> Result<()> {
    match op {
        Operation::Status { project } => {
            println!("{}", serde_json::to_string(&load(api, &project).await?)?);
            return Ok(());
        }
        Operation::History(query) => {
            println!("{}", query.get(api).await?);
            return Ok(());
        }
        Operation::Watch {
            project,
            confirm,
            interval_secs,
        } => {
            ensure!(confirm, "deployment requires --confirm");
            let _guard = lock(dir)?;
            return watch::run(api, dir, &project, interval_secs).await;
        }
        _ => {}
    }
    authorize(api).await?;
    if let Operation::Approve {
        project,
        assignment,
        sha256,
        revision,
        target,
        expected,
        request_id,
        confirm,
    } = op
    {
        ensure!(confirm, "approval requires --confirm");
        let expected = expected_operations(&target, &expected)?;
        let request_id = request_id.unwrap_or_else(Uuid::new_v4).to_string();
        load(api, &project).await?;
        let out=send(api,json!({"project":project,"assignment":assignment.to_string(),"targets":target,"revision":revision,
            "request_id":request_id,"expected":expected,"sha256":sha256,"action":"approve","confirm":true})).await?;
        println!("{out}");
        return Ok(());
    }
    let _guard = lock(dir)?;
    match op {
        Operation::Preview { project } => {
            ensure!(
                deliver(api, dir, &project, true).await?,
                "preview incomplete"
            );
        }
        Operation::Once { project, confirm } => {
            ensure!(confirm, "deployment requires --confirm");
            ensure!(
                deliver(api, dir, &project, false).await?,
                "some destinations require review"
            )
        }
        Operation::Reconcile {
            ref project,
            ref target,
            assignment,
            ..
        }
        | Operation::Verify {
            ref project,
            ref target,
            assignment,
            ..
        } => {
            let snapshot = load(api, project).await?;
            let id = assignment.to_string();
            let mut state = snapshot
                .targets
                .iter()
                .find(|s| &s.target.id == target)
                .context("unknown target")?
                .clone();
            let route = routes(dir, false)?
                .into_iter()
                .find(|r| r.target == state.target)
                .context("local destination mismatch")?;
            if let Operation::Verify { operation, .. } = op {
                state = history::lookup(api, state, &id, operation).await?;
            }
            ensure!(state.assignment.as_ref() == Some(&id), "wrong assignment");
            let grant = Approval {
                snapshot: &snapshot,
                state: &state,
                assignment: &id,
                uncertain: AtomicBool::new(false),
            };
            let (action, outcome) = match op {
                Operation::Reconcile {
                    remote_id,
                    not_published,
                    confirm,
                    operation,
                    ..
                } => {
                    ensure!(
                        confirm
                            && not_published != remote_id.is_some()
                            && state.status == "pending"
                            && state.operation == Some(operation.to_string()),
                        "confirm the pending operation with --remote-id or --not-published"
                    );
                    let mut result = match &route.adapter {
                        Adapter::Steam(adapter) => {
                            adapter.reconcile(api, &id, remote_id.as_deref(), not_published)?
                        }
                        Adapter::Folder(path) => {
                            let file = path.join(&id);
                            if not_published {
                                ensure!(
                                    matches!(file.symlink_metadata(),Err(e) if e.kind()==io::ErrorKind::NotFound),
                                    "delivery file exists or is inaccessible"
                                );
                                json!({"status":"failed"})
                            } else {
                                ensure!(
                                    remote_id.as_ref() == Some(&id),
                                    "remote id must equal assignment"
                                );
                                let d: Value = response(api.get(&format!("channels/{id}"))).await?;
                                verify_file(
                                    &file,
                                    d["sha256"].as_str().context("missing SHA-256")?,
                                )?;
                                json!({"status":"verified","remote_id":id})
                            }
                        }
                    };
                    if not_published {
                        result["reason"] = json!("not_published");
                    }
                    ("report", result)
                }
                Operation::Verify { directory, .. } => {
                    ensure!(
                        matches!(
                            state.status.as_str(),
                            "uploaded" | "reconciled" | "restored" | "verified"
                        ),
                        "expected an upload"
                    );
                    let Adapter::Steam(adapter) = &route.adapter else {
                        bail!("folder is verified during publication")
                    };
                    let receipt = adapter.verify(
                        api,
                        &id,
                        &directory,
                        state.remote_id.as_deref().context("missing BuildID")?,
                    )?;
                    ensure!(
                        state.remote_id.as_deref() == receipt["remote_id"].as_str(),
                        "wrong local BuildID"
                    );
                    ("verify", receipt)
                }
                _ => unreachable!(),
            };
            grant.transition(api, action, outcome.clone()).await?;
            println!("{outcome}");
        }
        _ => unreachable!(),
    }
    Ok(())
}
