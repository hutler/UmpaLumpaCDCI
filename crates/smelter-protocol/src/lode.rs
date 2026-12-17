//! Resolve branch heads with the Lode JSON CLI. Agent caches are private Lode
//! workspaces. Copy only tracked, clean files into each disposable job directory.
use crate::Source;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    fs,
    path::{Component, Path},
    process::{Command, Stdio},
};
use url::Url;

fn target(source: &Source) -> Result<(String, String)> {
    let url = Url::parse(&source.url).context("invalid Lode URL")?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    ensure!(
        (url.scheme() == "https" || (url.scheme() == "http" && local))
            && !source.url.contains(['@', '?', '#', '\\'])
            && !source
                .url
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
            && url.username().is_empty()
            && url.password().is_none()
            && url.host_str().is_some(),
        "expected Lode HTTPS URL without credentials (HTTP only on loopback)"
    );
    let depot = url.path().trim_matches('/');
    ensure!(
        !depot.is_empty() && !depot.starts_with('-') && !depot.contains(['/', '%']),
        "expected a Lode URL ending in one depot name"
    );
    ensure!(
        !source.branch.trim().is_empty()
            && !source.branch.starts_with('-')
            && !source.branch.chars().any(char::is_control),
        "invalid Lode branch"
    );
    Ok((url.origin().ascii_serialization(), depot.into()))
}

pub fn validate(source: &Source) -> Result<()> {
    target(source).map(|_| ())
}

fn call(server: &str, cwd: Option<&Path>, args: &[&str]) -> Result<Value> {
    let mut cmd = Command::new("lode");
    // Smelter supports host-scoped saved sessions and token files only.
    cmd.env_remove("LODE_TOKEN");
    // A token file is not selected by URL like saved CLI sessions are.
    if std::env::var_os("LODE_TOKEN_FILE").is_some_and(|p| !p.is_empty()) {
        let expected =
            std::env::var("LODE_SERVER").context("set LODE_SERVER alongside LODE_TOKEN_FILE")?;
        ensure!(
            Url::parse(&expected)?.origin().ascii_serialization() == server,
            "refusing to forward Lode token to another server"
        );
    }
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let result = cmd
        .args(["--json", "--server", server])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("could not start lode")?;
    let json: Value = serde_json::from_slice(&result.stdout)
        .with_context(|| format!("lode {} returned no valid JSON", args[0]))?;
    ensure!(
        result.status.success() && json["ok"] == true,
        "lode {} failed ({})",
        args[0],
        json["error"]["code"].as_str().unwrap_or("unknown")
    );
    Ok(json)
}

pub fn resolve(source: &Source) -> Result<String> {
    let (server, depot) = target(source)?;
    let data = call(
        &server,
        None,
        &[
            "log",
            "--depot",
            &depot,
            "--branch",
            &source.branch,
            "-n",
            "1",
        ],
    )?;
    ensure!(
        data["branch"] == source.branch && data["depot"] == depot,
        "Lode returned a different branch or depot"
    );
    let rev = data["revisions"][0]["rev"]
        .as_u64()
        .filter(|n| *n > 0)
        .context("no Lode revision found")?;
    Ok(rev.to_string())
}

fn clean(status: &Value, branch: &str) -> bool {
    let summary = &status["summary"];
    status["branch"] == branch
        && ["untracked", "changed", "conflicted"]
            .iter()
            .all(|key| summary[key] == 0)
        && summary["pending_merge"] == false
        && status["invalid"].as_array().is_some_and(Vec::is_empty)
}

fn export_file(src: &Path, dest: &Path, path: &str) -> Result<()> {
    ensure!(
        !path.is_empty() && !path.contains(['\\', ':']),
        "invalid Lode file path"
    );
    let mut file = src.to_owned();
    for component in Path::new(path).components() {
        ensure!(
            matches!(component, Component::Normal(_)),
            "invalid Lode file path"
        );
        file.push(component);
        ensure!(
            !file.symlink_metadata()?.is_symlink(),
            "Lode symlinks are unsupported"
        );
    }
    ensure!(file.is_file(), "missing Lode file");
    let dst = dest.join(path);
    fs::create_dir_all(dst.parent().context("missing parent")?)?;
    ensure!(!dst.try_exists()?, "colliding Lode paths");
    fs::copy(file, dst)?;
    Ok(())
}

pub fn sync(source: &Source, cache_dir: &Path, dest: &Path) -> Result<()> {
    let (server, depot) = target(source)?;
    let rev = source
        .revision
        .parse::<u64>()
        .context("invalid Lode revision")?;
    ensure!(
        rev > 0 && !dest.try_exists()?,
        "expected a revision and a fresh destination"
    );
    if cache_dir.try_exists()? {
        ensure!(cache_dir.symlink_metadata()?.is_dir(), "invalid Lode cache");
        let status = call(&server, Some(cache_dir), &["status"])?;
        ensure!(clean(&status, &source.branch), "dirty Lode cache");
    } else {
        fs::create_dir_all(cache_dir.parent().context("cache path")?)?;
        let path = cache_dir.to_str().context("invalid Lode cache path")?;
        let data = call(
            &server,
            None,
            &["checkout", "--branch", &source.branch, &depot, path],
        )?;
        ensure!(
            data["branch"] == source.branch && data["depot"] == depot,
            "unexpected Lode checkout"
        );
    }
    // checkout always follows HEAD. Even the first checkout must explicitly pin
    // and verify a historical revision before any job sees its contents.
    let update = call(
        &server,
        Some(cache_dir),
        &["update", "--rev", &source.revision],
    )
    .with_context(|| format!("Lode revision {rev} unavailable"))?;
    ensure!(
        update["rev"] == rev
            && update["branch"] == source.branch
            && update["obliterated"].as_array().is_some_and(Vec::is_empty),
        "incomplete Lode revision {rev}"
    );
    let status = call(&server, Some(cache_dir), &["status", "--unchanged"])?;
    ensure!(
        status["rev"] == rev && clean(&status, &source.branch),
        "Lode checkout not clean at revision {rev}"
    );
    fs::create_dir_all(dest)?;
    for item in status["files"]
        .as_array()
        .context("missing Lode file list")?
    {
        ensure!(item["status"] == "unchanged", "dirty Lode file");
        export_file(
            cache_dir,
            dest,
            item["path"].as_str().context("missing Lode path")?,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_credentials_and_invalid_depots() {
        for url in [
            "http://example.org/game",
            "https://secret@example.org/game",
            "https://example.org/game?token=x",
            "https://example.org/a/b",
            "https://example.org",
        ] {
            assert!(
                validate(&Source {
                    url: url.into(),
                    branch: "main".into(),
                    ..Default::default()
                })
                .is_err()
            );
        }
    }

    #[test]
    fn exports_only_plain_files() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let out = base.join("out");
        fs::write(base.join("source"), "data").unwrap();
        for path in ["../secret", "/secret", r"C:\secret"] {
            assert!(export_file(base, &out, path).is_err());
        }
        export_file(base, &out, "source").unwrap();
        assert_eq!(fs::read(out.join("source")).unwrap(), b"data");
    }
}
