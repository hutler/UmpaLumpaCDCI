//! Git CLI adapter. The agent cache holds only objects. A checkout is never
//! shared, and later jobs never resolve a branch a second time.
use crate::Source;
use anyhow::{Context, Result, ensure};
use std::path::Path;
use std::process::{Command, Stdio};
use std::{fs, io::Write};

fn oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn validate(source: &Source) -> Result<()> {
    ensure!(
        source.include.is_empty()
            && source.exclude.is_empty()
            && source.stream.is_none()
            && source.shelf.is_none(),
        "Lode options on Git source"
    );
    if let Some(pr) = &source.pr {
        ensure!(
            pr.number > 0
                && oid(&pr.head)
                && oid(&pr.base)
                && oid(&pr.tree)
                && (source.revision.is_empty() || source.revision == pr.head),
            "expected PR base, head revision and tree IDs"
        );
        // Never follow URLs supplied by a contributor's .gitmodules or
        // .lfsconfig with the checkout machine's credentials.
        ensure!(
            !source.submodules && !source.lfs && source.patches.is_empty(),
            "PR checkouts forbid submodules, LFS and local patches"
        );
    }
    for path in &source.sparse {
        ensure!(
            !path.starts_with('-')
                && !path
                    .chars()
                    .any(|c| c.is_control() || "\\:*?[]".contains(c))
                && path.split('/').all(|s| !matches!(s, "" | "." | "..")),
            "expected a relative sparse directory"
        );
    }
    ensure!(
        source
            .patches
            .iter()
            .all(|p| !p.trim().is_empty() && !p.contains('\0')),
        "invalid local Git patch"
    );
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
    git_input(dir, args, None)
}

fn git_input(dir: Option<&Path>, args: &[&str], input: Option<&str>) -> Result<String> {
    let mut cmd = Command::new("git");
    #[cfg(windows)]
    cmd.args(["-c", "core.longpaths=true"]);
    if let Some(path) = dir {
        cmd.current_dir(path);
    }
    // The operator's credential helper is needed only for remote access.
    // In particular a .gitattributes from a PR must never invoke host filters.
    if !matches!(args[0], "fetch" | "ls-remote" | "lfs" | "submodule") {
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_CONFIG_PARAMETERS");
    }
    let mut child = cmd
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("GIT_ALLOW_PROTOCOL", "https:ssh:file")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("could not start Git")?;
    let written = input.map(|bytes| child.stdin.take().unwrap().write_all(bytes.as_bytes()));
    let output = child.wait_with_output()?;
    // Remote diagnostics can include credentials or internal network details.
    ensure!(
        output.status.success(),
        "git {} failed ({})",
        args[0],
        output.status
    );
    if let Some(result) = written {
        result?;
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn resolve(source: &Source) -> Result<String> {
    validate(source)?;
    if let Some(pr) = &source.pr {
        return Ok(pr.head.clone());
    }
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
    ensure!(oid(&source.revision), "expected a complete Git object ID");
    ensure!(!dest.try_exists()?, "Git destination must be fresh");
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        // Git for Windows opens repository metadata before core.longpaths
        // takes effect. Leave room for refs/smelter/<64 hex digits>.lock.
        let deep = |p: &Path| p.as_os_str().encode_wide().count() + 84 >= 260;
        if deep(cache_dir) || deep(dest) {
            return sync_staged(source, cache_dir, dest);
        }
    }
    checkout(source, cache_dir, dest)
}

// Keep Git's own cwd short. The sync worker owns the cache exclusively until
// it writes the ready marker. Move the bare repository back even on failure.
#[cfg(windows)]
fn sync_staged(source: &Source, cache: &Path, dest: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    fs::create_dir_all(cache)?;
    ensure!(cache.symlink_metadata()?.is_dir(), "invalid Git cache");
    fs::create_dir_all(dest.parent().context("missing Git destination parent")?)?;
    // Keep staging on the agent volume whenever the cache parent is short.
    let parent = cache.parent().context("missing cache parent")?;
    let local = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(std::env::temp_dir);
    let base = if parent.as_os_str().encode_wide().count() <= 150 {
        parent
    } else {
        &local
    };
    let scratch = tempfile::Builder::new()
        .prefix("sm-git-")
        .tempdir_in(base)?;
    let objects = scratch.path().join("cache");
    let tree = scratch.path().join("tree");
    let hint = "use a short agent data directory on the same volume as LOCALAPPDATA";
    fs::rename(cache, &objects).context(hint)?;
    let result = checkout(source, &objects, &tree);
    if let Err(error) = fs::rename(&objects, cache) {
        let kept = scratch.keep();
        return Err(error)
            .with_context(|| format!("could not restore Git cache from {}", kept.display()));
    }
    result?;
    fs::rename(tree, dest).context(hint)?;
    Ok(())
}

fn checkout(source: &Source, cache_dir: &Path, dest: &Path) -> Result<()> {
    let sha = &source.revision;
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
    if let Some(pr) = &source.pr {
        let tree = git(Some(dest), &["rev-parse", &format!("{sha}^{{tree}}")])?;
        ensure!(tree.trim() == pr.tree, "Git PR tree mismatch");
    }
    if source.lfs || source.submodules {
        git(Some(dest), &["remote", "add", "origin", &source.url])?;
    }
    if !source.sparse.is_empty() {
        let mut args = vec!["sparse-checkout", "set", "--cone", "--"];
        args.extend(source.sparse.iter().map(String::as_str));
        git(Some(dest), &args)?;
    }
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
    if source.submodules {
        git(
            Some(dest),
            &["submodule", "update", "--init", "--recursive", "--checkout"],
        )?;
        let status = git(Some(dest), &["submodule", "status", "--recursive"])?;
        ensure!(
            status.lines().all(|entry| entry.starts_with(' ')),
            "incomplete Git submodules"
        );
    }
    if source.lfs {
        git(Some(dest), &["lfs", "pull", "origin"])?;
        let files = git(Some(dest), &["lfs", "ls-files", "--long"])?;
        ensure!(
            files
                .lines()
                .all(|line| line.as_bytes().get(65) == Some(&b'*')),
            "Git LFS content missing"
        );
    }
    for patch in &source.patches {
        git_input(
            Some(dest),
            &["apply", "--index", "--whitespace=nowarn", "-"],
            Some(patch),
        )
        .context("local Git patch cannot be applied to this revision")?;
    }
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
            ..Default::default()
        }
    }

    fn fixture(path: &Path) -> Result<()> {
        fs::create_dir(path)?;
        git(Some(path), &["init", "--object-format=sha1", "-b", "main"])?;
        git(Some(path), &["config", "user.name", "Test"])?;
        git(
            Some(path),
            &["config", "user.email", "test@example.invalid"],
        )?;
        fs::write(path.join("marker"), "one\n")?;
        git(Some(path), &["add", "marker"])?;
        git(Some(path), &["commit", "-m", "fixture"])?;
        Ok(())
    }

    #[test]
    #[cfg(windows)]
    fn long_cache_and_checkout_reuse_pinned_git_objects() -> Result<()> {
        let root = tempfile::tempdir_in(
            std::env::var_os("LOCALAPPDATA")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(std::env::temp_dir),
        )?;
        let repo = root.path().join("repo");
        fixture(&repo)?;
        let mut s = source(repo.to_str().unwrap().into());
        s.revision = resolve(&s)?;
        let mut deep = root.path().to_owned();
        while deep.as_os_str().len() < 260 {
            deep.push("long path");
        }
        let cache = deep.join("кэш");
        let first = deep.join("checkout");
        sync(&s, &cache, &first)?;
        assert_eq!(fs::read_to_string(first.join("marker"))?, "one\n");
        assert!(cache.join("HEAD").is_file());
        fs::rename(&repo, root.path().join("offline"))?;
        fs::write(first.join("marker"), "dirty")?;
        assert!(sync(&s, &cache, &first).is_err());
        let mut missing = s.clone();
        missing.revision = "a".repeat(40);
        assert!(sync(&missing, &cache, &deep.join("missing")).is_err());
        assert!(cache.join("HEAD").is_file());
        let retry = deep.join("retry");
        sync(&s, &cache, &retry)?;
        assert_eq!(fs::read_to_string(retry.join("marker"))?, "one\n");
        Ok(())
    }

    #[test]
    fn sparse_checkout_applies_local_patches_but_pr_requires_the_exact_tree() -> Result<()> {
        let root = tempfile::tempdir()?;
        let repo = root.path().join("repo");
        fixture(&repo)?;
        let mut s = source(repo.to_str().unwrap().into());
        let base = resolve(&s)?;
        for dir in ["src", "unrelated"] {
            fs::create_dir(repo.join(dir))?;
            fs::write(repo.join(dir).join("data"), "original\n")?;
        }
        git(Some(&repo), &["add", "."])?;
        git(Some(&repo), &["commit", "-m", "head"])?;
        s.revision = resolve(&s)?;
        s.sparse.push("src".into());
        s.patches
            .push("--- a/src/data\n+++ b/src/data\n@@ -1 +1 @@\n-original\n+patched\n".into());
        let cache = root.path().join("cache");
        let checkout = root.path().join("patched");
        sync(&s, &cache, &checkout)?;
        assert_eq!(fs::read_to_string(checkout.join("src/data"))?, "patched\n");
        assert!(!checkout.join("unrelated/data").exists());
        s.pr = Some(crate::PullRequest {
            number: 1,
            base,
            head: s.revision.clone(),
            tree: "1".repeat(40),
        });
        assert!(validate(&s).is_err());
        s.patches.clear();
        let pr = root.path().join("pr");
        assert!(
            sync(&s, &cache, &pr)
                .unwrap_err()
                .to_string()
                .contains("tree mismatch")
        );
        s.pr.as_mut().unwrap().tree = git(Some(&repo), &["rev-parse", "HEAD^{tree}"])?
            .trim()
            .into();
        let retry = root.path().join("retry");
        sync(&s, &cache, &retry)?;
        assert_eq!(fs::read_to_string(retry.join("src/data"))?, "original\n");
        Ok(())
    }

    #[test]
    fn trusted_submodule_uses_gitlink_instead_of_branch() -> Result<()> {
        let root = tempfile::tempdir()?;
        let repo = root.path().join("repo");
        let module = root.path().join("module");
        fixture(&repo)?;
        fixture(&module)?;
        let url = url::Url::from_directory_path(&module).unwrap();
        git(Some(&repo), &["submodule", "add", url.as_str(), "lib"])?;
        git(Some(&repo), &["commit", "-m", "dependency"])?;
        fs::write(module.join("marker"), "two\n")?;
        git(Some(&module), &["commit", "-am", "move"])?;
        let mut s = source(repo.to_str().unwrap().into());
        s.revision = resolve(&s)?;
        s.submodules = true;
        let dest = root.path().join("checkout");
        sync(&s, &root.path().join("cache"), &dest)?;
        assert_eq!(fs::read_to_string(dest.join("lib/marker"))?, "one\n");
        Ok(())
    }

    #[test]
    fn trusted_lfs_materializes_the_content() -> Result<()> {
        if git(None, &["lfs", "version"]).is_err() {
            eprintln!("git-lfs not installed, skipping local file transfer");
            return Ok(());
        }
        let root = tempfile::tempdir()?;
        let repo = root.path().join("repo");
        fixture(&repo)?;
        git(Some(&repo), &["lfs", "install", "--local", "--skip-repo"])?;
        fs::write(
            repo.join(".gitattributes"),
            "*.bin filter=lfs diff=lfs merge=lfs -text\n",
        )?;
        fs::write(repo.join("asset.bin"), b"binary asset\0")?;
        git(Some(&repo), &["add", "."])?;
        git(Some(&repo), &["commit", "-m", "asset"])?;
        assert!(git(Some(&repo), &["show", "HEAD:asset.bin"])?.contains("oid sha256:"));
        let mut s = source(url::Url::from_directory_path(&repo).unwrap().to_string());
        s.revision = resolve(&s)?;
        let dest = root.path().join("checkout");
        s.lfs = true;
        sync(&s, &root.path().join("cache"), &dest)?;
        assert_eq!(fs::read(dest.join("asset.bin"))?, b"binary asset\0");
        Ok(())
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
