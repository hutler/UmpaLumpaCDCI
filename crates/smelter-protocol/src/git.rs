//! Git CLI adapter. The agent cache holds only objects. A checkout is never
//! shared, and later jobs never resolve a branch a second time.
use crate::Source;
use anyhow::{Context, Result, ensure};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

fn oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn validate(source: &Source) -> Result<()> {
    let url = source.url.as_str();
    let absolute = url.starts_with('/')
        || url.starts_with(r"\\")
        || (url.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && matches!(url.as_bytes().get(1..3), Some(b":/" | b":\\")));
    let ssh = url
        .strip_prefix("git@")
        .is_some_and(|s| s.contains(':') && !s.contains('@'));
    let plain = url::Url::parse(url).is_ok_and(|uri| {
        url.starts_with(&format!("{}://", uri.scheme()))
            && matches!(uri.scheme(), "https" | "file" | "ssh")
            && (uri.scheme() == "file" || uri.host_str().is_some())
            && uri.password().is_none()
            && (uri.username().is_empty() || (uri.scheme() == "ssh" && uri.username() == "git"))
    });
    ensure!(
        (absolute || ssh || plain)
            && !url.chars().any(char::is_control)
            && !url.contains(['?', '#']),
        "expected an absolute path or Git URL without credentials"
    );
    let branch = source
        .branch
        .strip_prefix("refs/heads/")
        .unwrap_or(&source.branch);
    ensure!(
        !branch.starts_with('-')
            && !branch.ends_with('.')
            && !branch.contains("..")
            && !branch.contains("@{")
            && branch != "@"
            && !branch
                .chars()
                .any(|c| c.is_control() || " ~^:?*[\\".contains(c))
            && branch
                .split('/')
                .all(|s| !s.is_empty() && !s.starts_with('.') && !s.ends_with(".lock")),
        "invalid Git branch"
    );
    Ok(())
}

fn git(dir: Option<&Path>, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new("git");
    if let Some(path) = dir {
        cmd.current_dir(path);
    }
    let output = cmd
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("GIT_ALLOW_PROTOCOL", "https:ssh:file")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .stdin(Stdio::null())
        .output()
        .context("could not start Git")?;
    // Remote diagnostics can include credentials or internal network details.
    ensure!(
        output.status.success(),
        "git {} failed ({})",
        args[0],
        output.status
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn resolve(source: &Source) -> Result<String> {
    validate(source)?;
    let branch = &source.branch;
    if oid(branch) {
        return Ok(branch.to_ascii_lowercase());
    }
    let reference = if branch == "HEAD" || branch.starts_with("refs/heads/") {
        branch.clone()
    } else {
        format!("refs/heads/{branch}")
    };
    let refs = git(
        None,
        &["ls-remote", "--exit-code", "--", &source.url, &reference],
    )
    .context("Git remote or branch unavailable")?;
    let sha = refs
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .find_map(|(hash, name)| (name == reference && oid(hash)).then_some(hash))
        .context("Git branch not found")?;
    Ok(sha.to_ascii_lowercase())
}

pub fn sync(source: &Source, cache_dir: &Path, dest: &Path) -> Result<()> {
    validate(source)?;
    let sha = &source.revision;
    ensure!(oid(sha), "expected a complete Git object ID");
    ensure!(!dest.try_exists()?, "Git destination must be fresh");
    let format = if sha.len() == 64 {
        "--object-format=sha256"
    } else {
        "--object-format=sha1"
    };
    fs::create_dir_all(cache_dir)?;
    ensure!(
        !cache_dir.symlink_metadata()?.is_symlink(),
        "invalid Git cache"
    );
    if !cache_dir.join("HEAD").try_exists()? {
        git(Some(cache_dir), &["init", "--bare", format])?;
    }
    let commit = format!("{sha}^{{commit}}");
    if git(Some(cache_dir), &["cat-file", "-e", &commit]).is_err() {
        let target = format!("{sha}:refs/smelter/{sha}");
        git(
            Some(cache_dir),
            &[
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--",
                &source.url,
                &target,
            ],
        )
        .with_context(|| format!("Git revision {sha} is unavailable"))?;
    }
    // A standalone repository prevents a build from writing through a shared
    // worktree or hard link into the cache. Fetch exactly the selected commit.
    fs::create_dir_all(dest)?;
    git(Some(dest), &["init", format])?;
    let cache_dir = fs::canonicalize(cache_dir)?;
    let cache = cache_dir.to_str().context("invalid cache path")?;
    #[cfg(windows)]
    let cache = cache.strip_prefix(r"\\?\").unwrap_or(cache);
    git(
        Some(dest),
        &[
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--",
            cache,
            sha,
        ],
    )
    .with_context(|| format!("Git revision {sha} is unavailable in the cache"))?;
    git(Some(dest), &["checkout", "--detach", sha, "--"])?;
    ensure!(
        git(Some(dest), &["rev-parse", "HEAD"])?
            .trim()
            .eq_ignore_ascii_case(sha),
        "unexpected Git revision"
    );
    ensure!(
        git(Some(dest), &["status", "--porcelain", "--ignored"])?.is_empty(),
        "dirty Git checkout"
    );
    Ok(())
}

/// Return paths changed between two resolved commits, including deleted files.
pub fn changes(dir: &Path, from: &str, to: &str) -> Result<Vec<String>> {
    ensure!(oid(from) && oid(to), "expected complete Git object IDs");
    let text = git(
        Some(dir),
        &["diff", "--name-only", "--no-renames", "-z", from, to, "--"],
    )?;
    Ok(text.split_terminator('\0').map(String::from).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn source(url: String) -> Source {
        Source {
            kind: "git".into(),
            url,
            branch: "main".into(),
            path: "code".into(),
            revision: String::new(),
        }
    }

    #[test]
    fn rejects_credentials_and_patterns() {
        for url in [
            "https://TOKEN@host/repo",
            "https:///user:TOKEN@host/repo",
            "ssh://git:TOKEN@host/repo",
            "file:///tmp/x?token=TOKEN",
            "ext::TOKEN",
            "-oTOKEN",
        ] {
            let error = validate(&source(url.into())).unwrap_err();
            assert!(!error.to_string().contains("TOKEN"));
        }
        let mut s = source("git@hostname:group/project.git".into());
        validate(&s).unwrap();
        s.branch = "main*".into();
        assert!(validate(&s).is_err());
    }

    #[test]
    fn moving_branch_does_not_change_checkout() -> Result<()> {
        let root = tempfile::tempdir()?;
        let remote = root.path().join("remote git");
        fs::create_dir(&remote)?;
        git(
            Some(&remote),
            &["init", "--object-format=sha1", "-b", "main"],
        )?;
        let commit = |value: &str| -> Result<()> {
            fs::write(remote.join("asset file"), value)?;
            git(Some(&remote), &["add", "--", "asset file"])?;
            git(
                Some(&remote),
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "commit",
                    "--no-gpg-sign",
                    "-m",
                    "fixture",
                ],
            )?;
            Ok(())
        };
        commit("v1")?;
        let mut s = source(remote.to_str().unwrap().into());
        s.revision = resolve(&s)?;
        commit("v2")?;
        let head = resolve(&s)?;
        assert_ne!(s.revision, head);
        assert_eq!(changes(&remote, &s.revision, &head)?, ["asset file"]);
        let cache = root.path().join("cache");
        let before = root.path().join("before");
        sync(&s, &cache, &before)?;
        assert_eq!(fs::read_to_string(before.join("asset file"))?, "v1");
        fs::write(before.join("asset file"), "dirty")?;
        assert!(sync(&s, &cache, &before).is_err());
        let again = root.path().join("again");
        sync(&s, &cache, &again)?;
        assert_eq!(fs::read_to_string(again.join("asset file"))?, "v1");
        s.revision = "a".repeat(40);
        assert!(sync(&s, &cache, &root.path().join("missing")).is_err());
        Ok(())
    }
}
