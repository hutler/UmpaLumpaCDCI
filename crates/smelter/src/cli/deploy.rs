//! Dedicated publisher with explicit, immutable QA approvals.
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
    time::Duration,
};
use uuid::Uuid;

#[derive(Subcommand)]
pub(super) enum Operation {
    /// Emit the public destinations.json catalog. No network or credentials.
    Export,
    Status {
        project: String,
    },
    History {
        project: String,
    },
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
    if strict {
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
    response(api.get("deployments").query(&[("project", project)])).await
}
async fn send(api: &Api, params: Value) -> Result<Value> {
    response(api.post("deployments").json(&params)).await
}

pub(super) struct Approval<'a> {
    pub snapshot: &'a Snapshot,
    state: &'a State,
    assignment: &'a str,
}
impl Approval<'_> {
    pub fn id(&self) -> &str {
        self.assignment
    }
    pub async fn recheck(&self, api: &Api) -> Result<()> {
        let current = load(api, &self.state.target.project).await?;
        ensure!(
            current.revision == self.snapshot.revision
                && current.assignment.as_deref() == Some(self.id())
                && current.sha256 == self.snapshot.sha256
                && current.targets.iter().any(|t| t.target == self.state.target
                    && t.operation == self.state.operation
                    && t.status == "pending"),
            "approval changed while staging"
        );
        Ok(())
    }
    async fn transition(&self, api: &Api, action: &str, outcome: Value) -> Result<()> {
        send(api,json!({"action":action,"project":self.state.target.project,"assignment":self.assignment,
        "revision":self.snapshot.revision,"targets":[self.state.target.id],"operation":self.state.operation,
        "confirm":true,"status":outcome["status"],"remote_id":outcome["remote_id"]})).await?;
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
    if !dest.try_exists()? {
        let temp = tempfile::Builder::new()
            .prefix(".smelter-")
            .tempdir_in(path)?;
        let file = temp.path().join("package");
        d.fetch(api, &file).await?;
        fs::OpenOptions::new().write(true).open(&file)?.sync_all()?;
        grant.recheck(api).await?;
        // Never replace another publication, even if a different worker raced us.
        fs::hard_link(&file, &dest)?;
        #[cfg(unix)]
        fs::File::open(path)?.sync_all()?;
    }
    verify_file(&dest, &d.sha256)?;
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
        if !preview && state.status != "queued" {
            if matches!(
                state.status.as_str(),
                "pending" | "configuration_changed" | "expired"
            ) {
                failures = true
            }
            results.push(json!({"target":id,"status":state.status}));
            continue;
        }
        let Some(assignment) = snap.assignment.as_deref() else {
            continue;
        };
        let grant = Approval {
            snapshot: &snap,
            state,
            assignment,
        };
        let result: Result<Value> = async {
            if !preview {
                grant.transition(api, "claim", Value::Null).await?;
            }
            let out = route.run(api, &grant, preview).await?;
            if !preview {
                grant.transition(api, "report", out.clone()).await?;
            }
            Ok(out)
        }
        .await;
        match result {
            Ok(out) => results.push(json!({"target":id,"result":out})),
            Err(_) => {
                failures = true;
                results.push(json!({"target":id,"status":"check_history","message":"Inspect the target and reconcile any pending operation before retrying."}))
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

pub(super) async fn execute(api: &Api, dir: &Path, op: Operation) -> Result<()> {
    match &op {
        Operation::Status { project } => {
            println!("{}", serde_json::to_string(&load(api, project).await?)?);
            return Ok(());
        }
        Operation::History { project } => {
            let out: Value = response(
                api.get("deployments/history")
                    .query(&[("project", project)]),
            )
            .await?;
            println!("{out}");
            return Ok(());
        }
        _ => {}
    }
    let access: Value = response(api.get("access")).await?;
    ensure!(
        matches!(access["role"].as_str(), Some("publisher" | "admin")),
        "publisher role required"
    );
    if let Operation::Approve {
        project,
        assignment,
        sha256,
        revision,
        target,
        confirm,
    } = op
    {
        ensure!(confirm, "approval requires --confirm");
        let out = send(
            api,
            json!({"project":project,"assignment":assignment.to_string(),"targets":target,"revision":revision,
            "sha256":sha256,"action":"approve","confirm":true}),
        )
        .await?;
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
        Operation::Watch {
            project,
            confirm,
            interval_secs,
        } => {
            ensure!(confirm, "deployment requires --confirm");
            loop {
                deliver(api, dir, &project, false).await?;
                tokio::time::sleep(Duration::from_secs(interval_secs)).await;
            }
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
            let state = snapshot
                .targets
                .iter()
                .find(|s| &s.target.id == target)
                .context("unknown target")?;
            let route = routes(dir, false)?
                .into_iter()
                .find(|r| r.target == state.target)
                .context("local destination mismatch")?;
            let id = assignment.to_string();
            ensure!(state.assignment.as_ref() == Some(&id), "wrong assignment");
            let grant = Approval {
                snapshot: &snapshot,
                state,
                assignment: &id,
            };
            let (action, outcome) = match op {
                Operation::Reconcile {
                    remote_id,
                    not_published,
                    confirm,
                    ..
                } => {
                    ensure!(
                        confirm
                            && not_published != remote_id.is_some()
                            && state.status == "pending",
                        "confirm the pending outcome with --remote-id or --not-published"
                    );
                    let result = match &route.adapter {
                        Adapter::Steam(adapter) => {
                            adapter.reconcile(api, &id, remote_id.as_deref(), not_published)?
                        }
                        Adapter::Folder(path) => {
                            let file = path.join(&id);
                            if not_published {
                                ensure!(!file.try_exists()?, "delivery file exists");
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
                    ("report", result)
                }
                Operation::Verify { directory, .. } => {
                    ensure!(
                        matches!(
                            state.status.as_str(),
                            "uploaded" | "reconciled" | "restored"
                        ),
                        "expected an unverified upload"
                    );
                    let Adapter::Steam(adapter) = &route.adapter else {
                        bail!("folder is verified during publication")
                    };
                    ("verify", adapter.verify(api, &id, &directory)?)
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
