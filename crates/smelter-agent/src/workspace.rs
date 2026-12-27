//! Never reuse an attempt directory. Only trusted jobs can warm a VCS cache.
use crate::{
    Options, artifacts, credentials::Transfers, executor, extension, isolation, process_tree,
};
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use smelter_protocol::{
    Acceleration, Assignment, Capabilities, EXTENSION_WIRE, ExtensionRegistry, ExtensionStatus,
    Source, extensions, git, lode,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};
use sysinfo::System;
use tokio::{io::AsyncWriteExt, process::Command, sync::mpsc};

/// Ask the filesystem containing work, respecting mounts and user quotas.
#[cfg(windows)]
pub(crate) fn available_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: path is terminated and free is writable for this synchronous call.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

#[cfg(unix)]
pub(crate) fn available_bytes(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: statvfs initializes the output on success and does not retain pointers.
    let info = unsafe {
        if libc::statvfs(path.as_ptr(), info.as_mut_ptr()) != 0 {
            return None;
        }
        info.assume_init()
    };
    u64::try_from(u128::from(info.f_bavail) * u128::from(info.f_frsize)).ok()
}

#[derive(Clone)]
pub struct Worker {
    pub work: PathBuf,
    capabilities: Capabilities,
    transfers: Arc<Transfers>,
    isolation_image: Option<String>,
}

impl Worker {
    pub fn assigned(&self, token: &str) -> Self {
        let mut worker = self.clone();
        Arc::make_mut(&mut worker.transfers).token = token.into();
        worker
    }

    pub fn new(options: &Options, transfers: Arc<Transfers>) -> Result<Self> {
        let work = std::path::absolute(options.data_dir.join("work"))?;
        fs::create_dir_all(&work)?;
        let mut system = System::new();
        system.refresh_memory();
        let memory_mb =
            (system.total_memory() / 1_048_576).min(options.memory_mb.unwrap_or(u64::MAX));
        let capabilities = Capabilities {
            m2: true,
            isolation: options.isolation_image.is_some(),
            os: std::env::consts::OS.into(),
            memory_mb,
            labels: options.label.clone(),
            tools: options.tool.iter().cloned().collect(),
            gpu: options.gpu,
            ..Default::default()
        };
        Ok(Self {
            work,
            capabilities,
            transfers,
            isolation_image: options.isolation_image.clone(),
        })
    }

    pub fn capabilities(
        &self,
        previous: Option<&ExtensionRegistry>,
        lock_failed: bool,
        disk_mb: Option<u64>,
    ) -> Option<Capabilities> {
        let mut caps = self.capabilities.clone();
        let snapshot = (!lock_failed)
            .then(|| {
                extensions::Snapshot::changed(
                    self.work.parent().expect("absolute work directory"),
                    previous.map(|p| p.revision.as_str()),
                )
                .ok()
            })
            .flatten();
        let (revision, status) = match snapshot {
            Some(None) => return None,
            Some(Some(snapshot)) => {
                caps.extensions = snapshot
                    .available()
                    .into_iter()
                    .filter(|pin| matches!(pin.kind.as_str(), "source" | "step"))
                    .collect();
                if !caps.extensions.is_empty() {
                    caps.extension_wire = Some(EXTENSION_WIRE);
                }
                (snapshot.revision().to_owned(), ExtensionStatus::Ready)
            }
            None if previous.is_some_and(|p| p.status == ExtensionStatus::Invalid) => return None,
            None => {
                eprintln!("extension registry invalid or busy; extension assignments suspended");
                (String::new(), ExtensionStatus::Invalid)
            }
        };
        caps.extension_registry = Some(ExtensionRegistry {
            revision,
            status,
            source_provider: true,
        });
        caps.disk_mb = disk_mb.unwrap_or_default();
        caps.disk_measured_at_ms = disk_mb.and_then(|_| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_millis()
                .try_into()
                .ok()
        });
        if !caps.isolation
            && let Some(root) = self.work.parent()
            && let Ok(entries) = fs::read_dir(root.join("cache/trusted"))
        {
            for item in entries.flatten().take(256) {
                if item.path().extension().is_some_and(|s| s == "ready")
                    && let Ok(url) = fs::read_to_string(item.path())
                {
                    caps.cache.push(url);
                }
            }
        }
        Some(caps)
    }

    pub async fn run(
        &self,
        run_id: &str,
        id: &str,
        argv: &[String],
        job: Option<&Assignment>,
        log: mpsc::Sender<String>,
        acceleration: Option<&mut Acceleration>,
    ) -> Result<Option<i32>> {
        let isolated = job.is_some_and(|job| job.isolated);
        ensure!(
            isolated == self.isolation_image.is_some(),
            "agent trust level mismatch"
        );
        ensure!(
            isolated
                || job.is_none_or(|job| job
                    .sources
                    .iter()
                    .all(|s| s.pr.is_none() && s.shelf.is_none())),
            "PRs and shelves require an isolated agent"
        );
        let data = self.work.parent().context("missing agent directory")?;
        let request = match job {
            Some(job) => crate::accelerator::Request::check(data, job, argv).await?,
            None => None,
        };
        let cwd = self.work.join(id);
        fs::create_dir(&cwd).context("could not create fresh attempt directory")?;
        let _scratch = isolated.then(|| isolation::Scratch(cwd.clone()));
        // An unknown, replaced or abandoned directory is never a cleanup candidate.
        let owned = if isolated {
            None
        } else {
            crate::cleanup::identity(&cwd).ok()
        };
        let t = &self.transfers;
        if let Some(job) = job {
            if job.step.is_some() || job.sources.iter().any(|s| s.kind == "extension") {
                ensure!(
                    job.extension_wire == Some(EXTENSION_WIRE),
                    "unsupported extension protocol"
                );
                ensure!(
                    job.step.is_none() || argv.is_empty(),
                    "unexpected step command"
                );
            }
            if job.sources.iter().any(|s| s.kind != "extension") {
                let builtins: Vec<_> = job
                    .sources
                    .iter()
                    .filter(|s| s.kind != "extension")
                    .collect();
                sync_sources(&cwd, &builtins, isolated).await?;
            }
            for source in job.sources.iter().filter(|s| s.kind == "extension") {
                extension::sync(data, &cwd, source, run_id, id)
                    .await
                    .map_err(|_| {
                        anyhow::anyhow!("source extension failed or frozen tree mismatch")
                    })?;
            }
            artifacts::download(&t.client, &t.server, &t.token, id, job, &cwd).await?;
        }
        let code = if let Some(request) = request {
            request
                .run(
                    argv,
                    &cwd,
                    log.clone(),
                    acceleration.context("missing acceleration state")?,
                )
                .await?
        } else if let Some(job) = job.filter(|j| j.step.is_some()) {
            let code = extension::run(data, &cwd, job, run_id, id, &log).await?;
            Some(code)
        } else if let Some(image) = &self.isolation_image {
            isolation::run(image, argv, &cwd, log.clone()).await?
        } else {
            executor::execute(argv, &cwd, log.clone()).await?
        };
        let complete = || {
            if let Some(owner) = &owned
                && let Err(err) = crate::cleanup::complete(&self.work, id, owner)
            {
                eprintln!("Keeping workspace {id}: {err}");
            }
        };
        if let Some(job) = job
            && (code == Some(0) || job.artifacts.iter().any(|p| p == "game.jsonl"))
        {
            // A deterministic local failure after the command exits is a
            // completed attempt. Interrupted transfers still have no receipt.
            if !job.artifacts.iter().any(|p| p == "game.jsonl")
                && let Err(err) = artifacts::preflight(job, &cwd).await
            {
                complete();
                return Err(err);
            }
            artifacts::upload(
                &t.client,
                &t.server,
                &t.token,
                id,
                job,
                &cwd,
                code == Some(0),
            )
            .await?;
        }
        complete();
        Ok(code)
    }
}

// Running blocking Git/Lode calls in a separate process gives timeout, cancel
// and lost-session handling the same process-tree semantics as a compiler.
async fn sync_sources(cwd: &Path, sources: &[&Source], isolated: bool) -> Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    // Resolve these before changing directories. Lode also runs its update
    // and status commands with yet another working directory.
    for key in ["LODE_CONFIG_DIR", "LODE_TOKEN_FILE"] {
        if let Some(path) = std::env::var_os(key).filter(|p| !p.is_empty()) {
            command.env(key, std::path::absolute(path)?);
        }
    }
    command.env_remove("LODE_TOKEN");
    // Even a manually inherited Horde environment must not reach Git or Lode.
    for (name, _) in std::env::vars_os() {
        let key = name.to_string_lossy().to_ascii_uppercase();
        if key.starts_with("HORDE_") || key.starts_with("UE_HORDE") || key.starts_with("UBA_") {
            command.env_remove(name);
        }
    }
    command
        .arg("__smelter-sync")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let (mut child, _tree) = process_tree::spawn(&mut command)?;
    let bytes = serde_json::to_vec(&(sources, isolated))?;
    child
        .stdin
        .take()
        .context("missing source pipe")?
        .write_all(&bytes)
        .await?;
    let output = child.wait_with_output().await?;
    ensure!(
        output.status.success(),
        "source sync failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

pub fn sync_worker() -> Result<()> {
    let (sources, isolated): (Vec<Source>, bool) =
        serde_json::from_reader(std::io::stdin().lock())?;
    let cwd = std::env::current_dir()?;
    let work = cwd.parent().context("no work root")?;
    ensure!(
        work.file_name().is_some_and(|s| s == "work"),
        "expected an agent work directory"
    );
    let cache = if isolated {
        cwd.join(".smelter-sync")
    } else {
        work.parent()
            .context("no agent directory")?
            .join("cache/trusted")
    };
    fs::create_dir_all(&cache)?;
    ensure!(cache.symlink_metadata()?.is_dir(), "invalid cache");
    for source in sources {
        ensure!(
            isolated || (source.shelf.is_none() && source.pr.is_none()),
            "PRs and shelves require an isolated checkout"
        );
        ensure!(
            !isolated || (!source.submodules && !source.lfs),
            "isolated jobs forbid Git LFS and submodules"
        );
        ensure!(
            source.path.split('/').all(|part| !part.is_empty()
                && !part.contains(['\\', ':', '\0'])
                && !part.ends_with(['.', ' '])),
            "invalid source destination"
        );
        let dest = cwd.join(&source.path);
        ensure!(
            !source
                .path
                .split('/')
                .next()
                .is_some_and(|p| p.eq_ignore_ascii_case(".smelter-sync")),
            "reserved source destination"
        );
        let mut ancestor = cwd.clone();
        for part in source.path.split('/') {
            ancestor.push(part);
            if ancestor.try_exists()? {
                ensure!(
                    ancestor.symlink_metadata()?.is_dir(),
                    "invalid destination ancestor"
                );
            }
        }
        let key = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(
                &source.kind,
                &source.url,
                &source.branch,
                &source.include,
                &source.exclude
            ))?)
        );
        let dir = cache.join(&key);
        let marker = cache.join(format!("{key}.ready"));
        // An interrupted update can leave a partial checkout or a stale lock.
        // Never feed that workspace to another job.
        if marker.try_exists()? {
            fs::remove_file(&marker)?;
        } else if dir.try_exists()? {
            ensure!(dir.symlink_metadata()?.is_dir(), "invalid cache directory");
            fs::remove_dir_all(&dir)?;
        }
        match source.kind.as_str() {
            "git" => {
                git::sync(&source, &dir, &dest)?;
                if isolated {
                    fs::remove_dir_all(dest.join(".git"))?;
                }
            }
            "lode" => lode::sync(&source, &dir, &dest)?,
            _ => bail!("unsupported source type"),
        }
        if isolated {
            fs::remove_dir_all(dir)?;
        } else {
            fs::write(marker, &source.url)?;
        }
    }
    if isolated {
        fs::remove_dir(cache)?;
        isolation::check_tree(&cwd)?;
    }
    Ok(())
}
