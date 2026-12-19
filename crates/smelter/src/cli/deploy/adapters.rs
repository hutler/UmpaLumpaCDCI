//! Local profile types and built-in adapters. The worker only dispatches actions.
use super::super::steam;
use super::{Api, Approval, Failure, Local, Target, active, check, external, response};
use crate::deployment::{External, Provider, fingerprint};
use anyhow::{Context, Result, bail, ensure};
use futures_util::future::LocalBoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum SettingsKind {
    BuildReceiver {
        identity: smelter_protocol::extensions::Identity,
        directory: PathBuf,
    },
    External {
        identity: smelter_protocol::extensions::Identity,
        directory: PathBuf,
    },
    Folder {
        directory: PathBuf,
    },
    Steam {
        #[serde(default)]
        legacy: bool,
    },
}

impl SettingsKind {
    pub fn invalid_code(&self, dir: &Path, id: &str) -> &'static str {
        match self {
            Self::Steam { legacy } => {
                let profile = if *legacy {
                    dir.to_path_buf()
                } else {
                    dir.join("targets").join(id)
                };
                if profile.join("steam.json").is_file() {
                    "steam_profile_invalid"
                } else {
                    "steam_profile_missing"
                }
            }
            Self::External { .. } | Self::BuildReceiver { .. } => "external_profile_invalid",
            Self::Folder { directory } => {
                if directory.is_absolute() && directory.is_dir() {
                    "folder_overlap"
                } else {
                    "folder_unavailable"
                }
            }
        }
    }
}

pub(super) struct Route {
    pub target: Target,
    pub adapter: Box<dyn Adapter>,
}

#[derive(Clone, Copy)]
pub(super) enum Action<'a> {
    Preview,
    Publish,
    Reconcile {
        remote: Option<&'a str>,
        absent: bool,
    },
    Verify {
        directory: &'a Path,
        remote: &'a str,
    },
}

pub(super) trait Adapter {
    fn check(&self, probe: bool) -> Result<Option<&'static str>, &'static str>;
    fn exportable(&self) -> Result<()> {
        Ok(())
    }
    fn invoke<'a>(
        &'a self,
        api: &'a Api,
        grant: &'a Approval<'_>,
        action: Action<'a>,
    ) -> LocalBoxFuture<'a, Result<Value>>;
}

fn receiver(dir: &Path, directory: &Path) -> Result<PathBuf> {
    ensure!(
        directory.is_absolute() && directory.is_dir(),
        "folder destination must be an existing absolute directory"
    );
    let path = directory.canonicalize()?;
    let data = dir.canonicalize()?;
    ensure!(
        !path.starts_with(&data) && !data.starts_with(&path),
        "keep delivery files outside publisher data"
    );
    Ok(path)
}

pub(super) fn route(dir: &Path, spec: Local) -> Result<Route> {
    let mut extension = None;
    let build_receiver = matches!(&spec.adapter, SettingsKind::BuildReceiver { .. });
    let (adapter, provider, destination, identity): (Box<dyn Adapter>, _, _, _) = match spec.adapter
    {
        SettingsKind::BuildReceiver {
            identity,
            directory,
        }
        | SettingsKind::External {
            identity,
            directory,
        } => {
            let path = receiver(dir, &directory)?;
            let ext = External {
                build_receiver,
                scope: fingerprint(&("folder", &path))?,
                identity: identity.clone(),
            };
            let profile = ext.profile(&spec.id, &spec.project)?;
            let destination = ext.destination(&spec.id);
            extension = Some(ext);
            (
                Box::new(external::Receiver {
                    dir: dir.to_owned(),
                    path,
                    identity,
                }),
                Provider::External,
                destination,
                profile,
            )
        }
        SettingsKind::Folder { directory } => {
            let path = receiver(dir, &directory)?;
            let identity = fingerprint(&("folder", &path))?;
            (
                Box::new(path),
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
                Box::new(steam::Adapter {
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
        extension,
        destination,
        fingerprint: identity,
        rollback: provider.rollback(),
    };
    Ok(Route { target, adapter })
}

impl Adapter for steam::Adapter {
    fn check(&self, _probe: bool) -> Result<Option<&'static str>, &'static str> {
        self.check()
    }
    fn invoke<'a>(
        &'a self,
        api: &'a Api,
        grant: &'a Approval<'_>,
        action: Action<'a>,
    ) -> LocalBoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match action {
                Action::Publish | Action::Preview => {
                    self.run(api, grant, matches!(action, Action::Preview))
                        .await
                }
                Action::Reconcile { remote, absent } => {
                    self.reconcile(api, grant.id(), remote, absent)
                }
                Action::Verify { directory, remote } => {
                    self.verify(api, grant.id(), directory, remote)
                }
            }
        })
    }
}

impl Adapter for PathBuf {
    fn check(&self, probe: bool) -> Result<Option<&'static str>, &'static str> {
        if probe {
            check::probe_folder(self).map_err(|_| "folder_probe_failed")?;
        }
        Ok(None)
    }
    fn invoke<'a>(
        &'a self,
        api: &'a Api,
        grant: &'a Approval<'_>,
        action: Action<'a>,
    ) -> LocalBoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            match action {
                Action::Publish | Action::Preview => {
                    folder(api, self, grant, matches!(action, Action::Preview)).await
                }
                Action::Reconcile { remote, absent } => {
                    let id = grant.id();
                    let file = self.join(id);
                    if absent {
                        ensure!(
                            matches!(file.symlink_metadata(),Err(e) if e.kind()==io::ErrorKind::NotFound),
                            "delivery file exists or is inaccessible"
                        );
                        Ok(json!({"status":"failed"}))
                    } else {
                        ensure!(remote == Some(id), "remote id must equal assignment");
                        let d: Value = response(api.get(&format!("channels/{id}"))).await?;
                        verify_file(&file, d["sha256"].as_str().context("missing SHA-256")?)?;
                        Ok(json!({"status":"verified","remote_id":id}))
                    }
                }
                Action::Verify { .. } => bail!("folder is verified during publication"),
            }
        })
    }
}

pub(super) fn verify_file(path: &Path, sha: &str) -> Result<()> {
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
