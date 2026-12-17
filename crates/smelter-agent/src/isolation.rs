//! A dedicated agent runs only containers. The host resolves sources before
//! starting Docker. Only the exported tree is mounted into the container.
use crate::executor;
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tokio::sync::mpsc;

pub fn image(value: &str) -> Result<String, String> {
    let digest = value.rsplit_once('@').map_or(value, |(_, digest)| digest);
    if !value.starts_with('-')
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
        && digest
            .strip_prefix("sha256:")
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        Ok(value.into())
    } else {
        Err("expected a local sha256:... image ID or repository@sha256:...".into())
    }
}

pub fn check_tree(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        ensure!(
            kind.is_file() || kind.is_dir(),
            "isolated jobs require plain files and directories"
        );
        ensure!(
            !entry.file_name().eq_ignore_ascii_case(".git"),
            "unexpected Git metadata in exported tree"
        );
        if kind.is_dir() {
            check_tree(&entry.path())?;
        }
    }
    Ok(())
}

/// Remove private source and artifact copies also on cancellation.
pub struct Scratch(pub PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!(
                "Failed to clean isolated directory {}: {error}",
                self.0.display()
            );
        }
    }
}

// Killing the local Docker CLI does not necessarily terminate a container.
// The cidfile lives outside /work and can only refer to our own container.
struct Container(PathBuf);

impl Drop for Container {
    fn drop(&mut self) {
        let Ok(id) = fs::read_to_string(&self.0) else {
            return;
        };
        let id = id.trim();
        if id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
            let _ = Command::new("docker")
                .args(["rm", "--force", id])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

fn arguments(
    image: &str,
    argv: &[String],
    cwd: &Path,
    config: &Path,
    cid: &Path,
) -> Result<Vec<String>> {
    let (program, args) = argv.split_first().context("missing isolated command")?;
    ensure!(!program.is_empty(), "missing isolated command");
    let path = cwd.to_str().context("expected UTF-8 work directory")?;
    ensure!(
        !path.contains([',', '"', '\r', '\n']),
        "invalid Docker bind path"
    );
    #[cfg(unix)]
    let user = {
        use std::os::unix::fs::MetadataExt;
        let owner = cwd.metadata()?;
        ensure!(
            owner.uid() != 0,
            "run isolated agent as an unprivileged user"
        );
        format!("{}:{}", owner.uid(), owner.gid())
    };
    #[cfg(windows)]
    let user = "65534:65534".to_owned();
    let mut command = vec![
        "docker",
        "--config",
        config.to_str().context("invalid Docker config path")?,
        "run",
        "--rm",
        "--cidfile",
        cid.to_str().context("invalid Docker cidfile")?,
        "--pull=never",
        "--network=none",
        "--read-only",
        "--tmpfs",
        "/tmp:rw,nosuid,nodev,size=512m",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--pids-limit=512",
        "--user",
        &user,
        "--mount",
        &format!("type=bind,src={path},dst=/work"),
        "--workdir",
        "/work",
        "--entrypoint",
        program,
        "--",
        image,
    ]
    .into_iter()
    .map(String::from)
    .collect::<Vec<_>>();
    command.extend_from_slice(args);
    Ok(command)
}

pub async fn run(
    image: &str,
    argv: &[String],
    cwd: &Path,
    log: mpsc::Sender<String>,
) -> Result<Option<i32>> {
    // Docker otherwise copies proxy credentials from the host config.
    let config = cwd.with_extension("docker");
    fs::create_dir(&config)?;
    let _scratch = Scratch(config.clone());
    let mut container = Container(config.join("cid"));
    let command = arguments(image, argv, cwd, &config, &container.0)?;
    let result = executor::execute(&command, &config, log).await?;
    // Docker --rm handles normal completion. Drop handles client termination.
    if result.is_some_and(|code| (0..125).contains(&code)) {
        container.0.clear();
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolation_requires_digest_and_no_metadata() -> Result<()> {
        assert!(image("alpine:latest").is_err());
        assert!(image("--network=host").is_err());
        assert!(image(&format!("busybox@sha256:{}", "a".repeat(64))).is_ok());
        let dir = tempfile::tempdir()?;
        let src = dir.path().join("tree");
        fs::create_dir(&src)?;
        fs::write(src.join("plain"), "ok")?;
        check_tree(dir.path())?;
        fs::write(src.join(".git"), "gitdir: ...")?;
        assert!(check_tree(dir.path()).is_err());
        fs::remove_file(src.join(".git"))?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path(), src.join("link"))?;
            assert!(check_tree(dir.path()).is_err());
        }
        drop(Scratch(src.clone()));
        assert!(!src.exists());
        Ok(())
    }
}
