//! Resolve branch heads with the Lode JSON CLI. Agent caches are private Lode
//! workspaces. Copy only tracked, clean files into each disposable job directory.
use crate::Source;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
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
    target(source)?;
    ensure!(
        source.pr.is_none()
            && !source.lfs
            && !source.submodules
            && source.sparse.is_empty()
            && source.patches.is_empty(),
        "Git options on Lode source"
    );
    ensure!(
        source
            .stream
            .as_deref()
            .is_none_or(|s| matches!(s, "mainline" | "development" | "release")),
        "invalid Lode stream type"
    );
    ensure!(
        source
            .include
            .iter()
            .chain(&source.exclude)
            .all(|s| !s.is_empty() && !s.starts_with('-') && !s.chars().any(char::is_control)),
        "invalid Lode view"
    );
    if let Some(shelf) = &source.shelf {
        ensure!(
            shelf.id > 0 && shelf.version > 0,
            "invalid Lode shelf or version"
        );
    }
    Ok(())
}

fn call(server: &str, workspace: Option<&Path>, args: &[&str]) -> Result<Value> {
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
    if let Some(dir) = workspace {
        // Windows can reject a long process working directory before Lode starts.
        cmd.arg("-C").arg(dir);
    }
    let result = cmd
        .args(["--json", "--server", server])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("could not start lode")?;
    let json: Value = serde_json::from_slice(&result.stdout)
        .with_context(|| format!("lode {} returned no valid JSON", args[0]))?;
    if args.starts_with(&["shelf", "show", "--depot"]) && json["error"]["code"] == "usage" {
        anyhow::bail!(
            "lode shelf show failed (usage). Check that the CLI on PATH supports --depot (tested with Lode 0.5.3)"
        );
    }
    ensure!(
        result.status.success() && json["ok"] == true,
        "lode {} failed ({})",
        args[0],
        json["error"]["code"].as_str().unwrap_or("unknown")
    );
    Ok(json)
}

/// Read-only inspection of an operator's workspace, never of the agent's cache.
pub fn inspect(workspace: &Path, url: &str, shelf: Option<u64>) -> Result<Value> {
    let (server, depot) = target(&Source {
        url: url.into(),
        branch: "main".into(),
        ..Default::default()
    })?;
    let read = |args: &[&str]| call(&server, Some(workspace), args);
    let log = read(&["log", "-v"])?;
    ensure!(log["depot"] == depot, "workspace depot mismatch");
    let mut result = json!({
        "history": log,
        "changelists": read(&["changelist", "list"])?["changelists"],
        "locks": read(&["locks"])?["locks"],
        "diff": read(&["diff"])?["files"],
        "streams": read(&["branch", "tree"])?["tree"],
        "view": read(&["view", "show"])?["view"],
    });
    if let Some(id) = shelf {
        result["shelf"] = read(&["shelf", "diff", &id.to_string()])?;
    }
    Ok(result)
}

fn shelf_info(source: &Source) -> Result<Value> {
    let (server, depot) = target(source)?;
    let shelf = source.shelf.as_ref().context("missing Lode shelf")?;
    let data = call(
        &server,
        None,
        &["shelf", "show", "--depot", &depot, &shelf.id.to_string()],
    )?;
    ensure!(
        data["id"] == shelf.id
            && data["version"] == shelf.version
            && data["branch"] == source.branch
            && data["state"] == "open",
        "Lode shelf {}@{} no longer available on requested branch",
        shelf.id,
        shelf.version
    );
    Ok(data)
}

pub fn resolve(source: &Source) -> Result<String> {
    validate(source)?;
    if source.shelf.is_some() {
        let base = shelf_info(source)?["base_rev"]
            .as_u64()
            .filter(|n| *n > 0)
            .context("missing Lode shelf base revision")?;
        return Ok(base.to_string());
    }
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

fn verify_application(source: &Source, info: &Value, applied: &Value) -> Result<BTreeSet<String>> {
    let shelf = source.shelf.as_ref().context("missing Lode shelf")?;
    ensure!(
        applied["shelf"] == shelf.id && applied["version"] == shelf.version,
        "unshelve returned another shelf version"
    );
    let paths = |value: &Value| -> Result<BTreeSet<String>> {
        value
            .as_array()
            .context("missing Lode shelf paths")?
            .iter()
            .map(|file| {
                file["path"]
                    .as_str()
                    .map(String::from)
                    .context("missing Lode shelf path")
            })
            .collect()
    };
    let expected = paths(&info["changes"])?;
    ensure!(
        !expected.is_empty()
            && expected == paths(&applied["files"])?
            && applied["files"]
                .as_array()
                .is_some_and(|files| files.iter().all(|file| file["outcome"] == "applied")),
        "Lode shelf only partially applied, check workspace view"
    );
    Ok(expected)
}

pub fn sync(source: &Source, cache_dir: &Path, dest: &Path) -> Result<()> {
    validate(source)?;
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
        let mut args = vec!["checkout", "--branch", &source.branch];
        for pattern in &source.include {
            args.extend(["--include", pattern]);
        }
        for pattern in &source.exclude {
            args.extend(["--exclude", pattern]);
        }
        args.extend([&depot, path]);
        let data = call(&server, None, &args)?;
        ensure!(
            data["branch"] == source.branch && data["depot"] == depot,
            "unexpected Lode checkout"
        );
    }
    let view = call(&server, Some(cache_dir), &["view", "show"])?;
    ensure!(
        view["view"]["include"] == json!(source.include)
            && view["view"]["exclude"] == json!(source.exclude),
        "unexpected Lode workspace view"
    );
    if let Some(stream) = &source.stream {
        let list = call(&server, Some(cache_dir), &["branch", "list"])?;
        ensure!(
            list["branches"].as_array().is_some_and(|branches| branches
                .iter()
                .any(|b| b["name"] == source.branch && b["stream"] == *stream)),
            "unexpected Lode stream type"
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
    let mut status = call(&server, Some(cache_dir), &["status", "--unchanged"])?;
    ensure!(
        status["rev"] == rev && clean(&status, &source.branch),
        "Lode checkout not clean at revision {rev}"
    );
    let mut changes = BTreeSet::new();
    if let Some(shelf) = &source.shelf {
        let info = shelf_info(source)?;
        ensure!(info["base_rev"] == rev, "Lode shelf base revision mismatch");
        // Even after verifying the server metadata a new version can race
        // unshelve. The CLI reports the actual version it materialized.
        let applied = call(
            &server,
            Some(cache_dir),
            &["unshelve", &shelf.id.to_string()],
        )?;
        changes = verify_application(source, &info, &applied)?;
        status = call(&server, Some(cache_dir), &["status", "--unchanged"])?;
        ensure!(
            status["rev"] == rev
                && status["branch"] == source.branch
                && status["summary"]["untracked"] == 0
                && status["summary"]["conflicted"] == 0
                && status["invalid"].as_array().is_some_and(Vec::is_empty),
            "invalid Lode shelf checkout"
        );
    }
    fs::create_dir_all(dest)?;
    for item in status["files"]
        .as_array()
        .context("missing Lode file list")?
    {
        let path = item["path"].as_str().context("missing Lode path")?;
        if item["status"] != "unchanged" {
            ensure!(changes.remove(path), "unexpected dirty Lode file");
            if item["status"] == "deleted" {
                continue;
            }
            ensure!(
                matches!(item["status"].as_str(), Some("added" | "modified")),
                "unsupported Lode change"
            );
        }
        export_file(cache_dir, dest, path)?;
    }
    ensure!(changes.is_empty(), "missing Lode shelf changes");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_changed_or_partially_applied_shelf() -> Result<()> {
        let source = Source {
            shelf: Some(crate::Shelf { id: 17, version: 2 }),
            ..Default::default()
        };
        let info = json!({"changes":[{"path":"game"}]});
        let mut applied =
            json!({"shelf":17,"version":2,"files":[{"path":"game","outcome":"applied"}]});
        assert!(verify_application(&source, &info, &applied)?.contains("game"));
        applied["version"] = json!(3);
        assert!(verify_application(&source, &info, &applied).is_err());
        applied["version"] = json!(2);
        applied["files"][0]["outcome"] = json!("skipped");
        assert!(verify_application(&source, &info, &applied).is_err());
        applied["files"] = json!([]);
        assert!(verify_application(&source, &info, &applied).is_err());
        Ok(())
    }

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
