//! The local source provider binds logical refs to a small, operator-owned tree.
//! The module receives metadata only. The host reads and hashes the actual bytes.
use super::Source;
use crate::extensions;
use crate::resources::{Role, SourceGrant};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const SOURCE_LIMIT: usize = 16 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);
mod snapshot;
pub use snapshot::{snapshot_binding, snapshot_revision};

pub fn name(s: &str) -> bool {
    s.len() <= 64
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_'))
        && portable(s)
}

pub fn token(s: &str) -> bool {
    s.len() <= 128
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
        && portable(s)
}

pub fn revision(s: &str) -> bool {
    token(s) && !s.eq_ignore_ascii_case("refs")
}

// Keep the first provider portable between Windows and Unix, including devices,
// alternate streams, case aliases and short DOS names.
fn portable(s: &str) -> bool {
    let stem = s
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !s.is_empty()
        && !s.ends_with(['.', ' '])
        && !s.eq_ignore_ascii_case(".git")
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b" ._-".contains(&c))
        && !matches!(stem.as_str(), "NUL" | "CON" | "PRN" | "AUX")
        && !["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix)
                .is_some_and(|s| s.len() == 1 && s.as_bytes()[0].is_ascii_digit())
        })
}

fn metadata(path: &Path) -> Result<fs::Metadata> {
    let m = path.symlink_metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(m.file_attributes() & 0x400 == 0, "source reparse point");
    }
    ensure!(m.is_dir() || m.is_file(), "source link or special file");
    Ok(m)
}

fn root(data: &Path, id: &str) -> Result<PathBuf> {
    ensure!(name(id), "invalid source name");
    let dir = data.join("extension-sources");
    ensure!(metadata(&dir)?.is_dir(), "invalid source catalog");
    let dir = dir.join(id);
    ensure!(metadata(&dir)?.is_dir(), "invalid source directory");
    Ok(dir)
}

fn read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    ensure!(
        metadata(path)?.is_file(),
        "source input must be a regular file"
    );
    let file = File::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(file.metadata()?.nlink() == 1, "source has hard links");
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the File owns the live handle and info is writable.
        ensure!(
            unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0
                && info.nNumberOfLinks == 1,
            "source file link count unavailable or not one"
        );
    }
    let mut bytes = Vec::new();
    file.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "source exceeds size limit");
    Ok(bytes)
}

struct Tree {
    entries: usize,
    remaining: usize,
    files: BTreeMap<String, (usize, [u8; 32])>,
}

impl Tree {
    fn scan(&mut self, dir: &Path, prefix: &str, stage: Option<&Path>, depth: usize) -> Result<()> {
        ensure!(
            depth <= 32 && metadata(dir)?.is_dir(),
            "invalid source tree"
        );
        let mut names = BTreeSet::new();
        for item in fs::read_dir(dir)? {
            self.entries += 1;
            ensure!(self.entries <= 1024, "too many source entries");
            let item = item?;
            let name = item.file_name();
            let name = name.to_str().context("invalid source filename")?;
            ensure!(
                portable(name) && names.insert(name.to_ascii_lowercase()),
                "ambiguous source filename"
            );
            let key = format!("{prefix}{name}");
            let path = item.path();
            if metadata(&path)?.is_dir() {
                self.scan(&path, &format!("{key}/"), stage, depth + 1)?;
                continue;
            }
            let content = read(&path, self.remaining)?;
            self.remaining -= content.len();
            if let Some(stage) = stage {
                let dest = stage.join(&key);
                fs::create_dir_all(dest.parent().context("missing stage")?)?;
                File::create_new(dest)?.write_all(&content)?;
            }
            self.files
                .insert(key, (content.len(), Sha256::digest(&content).into()));
        }
        Ok(())
    }

    fn digest(root: &Path, id: &str, stage: Option<&Path>) -> Result<String> {
        ensure!(revision(id), "invalid source revision");
        let mut tree = Self {
            entries: 0,
            remaining: SOURCE_LIMIT,
            files: BTreeMap::new(),
        };
        tree.scan(&root.join(id), "", stage, 0)?;
        Ok(tree.hash())
    }

    fn hash(&self) -> String {
        let mut sha = Sha256::new();
        for (path, (size, digest)) in &self.files {
            sha.update((path.len() as u32).to_be_bytes());
            sha.update(path.as_bytes());
            sha.update((*size as u64).to_be_bytes());
            sha.update(digest);
        }
        format!("{:x}", sha.finalize())
    }
}

/// Called once per new project snapshot. Never called by retries.
pub fn resolve(data: &Path, source: &mut Source, project: &str) -> Result<()> {
    let pin = source.pin.as_ref().context("missing source pin")?;
    ensure!(token(&source.branch), "invalid source ref");
    let grant = match source.provider.as_deref() {
        None => None,
        Some("snapshot") => Some(SourceGrant::open(
            data,
            Role::Server,
            project,
            &source.url,
            pin,
        )?),
        _ => anyhow::bail!("unexpected source provider"),
    };
    let dir = match &grant {
        Some(grant) => grant.root().to_owned(),
        None => root(data, &source.url)?,
    };
    let refs = dir.join("refs");
    ensure!(metadata(&refs)?.is_dir(), "invalid source refs");
    let bytes = read(&refs.join(&source.branch), 130)?;
    let id = std::str::from_utf8(&bytes)?.trim_end_matches(['\n', '\r']);
    let digest = if grant.is_some() {
        snapshot::index(&dir, id)?.hash()
    } else {
        Tree::digest(&dir, id, None)?
    };
    let resource = json!({"revision":id,"tree_sha256":digest});
    let output = extensions::invoke_blocking(
        data,
        pin,
        "resolve",
        json!({"source":source.url,"ref":source.branch}),
        if grant.is_some() {
            json!({"refs":{(source.branch.as_str()):resource}})
        } else {
            resource.clone()
        },
        TIMEOUT,
    )?;
    ensure!(output == resource, "source resolution mismatch");
    if let Some(grant) = grant {
        grant.check()?;
        source.provider = Some(format!("snapshot:{project}:{}", grant.fingerprint()));
    }
    source.revision = id.to_owned();
    source.tree_sha256 = digest;
    Ok(())
}

/// The blocking task can only fill a private temporary directory. If cancellation
/// drops the future, no task retains the authority to attach that directory.
pub async fn stage(
    data: &Path,
    source: &Source,
    run: &str,
    attempt: &str,
) -> Result<tempfile::TempDir> {
    let pin = source.pin.as_ref().context("missing source pin")?;
    ensure!(
        pin.kind == "source" && source.extension.as_ref() == Some(&pin.id),
        "wrong source pin"
    );
    let grant = if let Some(binding) = &source.provider {
        let (project, fingerprint) =
            snapshot_binding(binding).context("invalid provider binding")?;
        let grant = SourceGrant::open(data, Role::Agent, project, &source.url, pin)?;
        ensure!(
            grant.fingerprint() == fingerprint,
            "source binding mismatch"
        );
        Some(grant)
    } else {
        None
    };
    let input = json!({"source":source.url,"revision":source.revision,"tree_sha256":source.tree_sha256,
        "run_id":run,"attempt_id":attempt});
    let resource = json!({"revision":source.revision,"tree_sha256":source.tree_sha256});
    let output = extensions::invoke(data, pin, "sync", input, resource.clone(), TIMEOUT).await?;
    ensure!(output == resource, "source sync mismatch");
    let data = data.to_owned();
    let id = source.revision.clone();
    let name = source.url.clone();
    let expected = source.tree_sha256.clone();
    tokio::task::spawn_blocking(move || {
        let stage = tempfile::tempdir_in(&data)?;
        if let Some(grant) = grant {
            grant.check()?;
            snapshot::materialize(grant.root(), &id, &expected, stage.path())?;
            grant.check()?;
        } else {
            let dir = root(&data, &name)?;
            let hash = Tree::digest(&dir, &id, Some(stage.path()))?;
            ensure!(hash == expected, "source tree hash mismatch");
        }
        Ok(stage)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_tree_is_portable_and_cannot_read_other_files() -> Result<()> {
        for s in [
            "..", ".git", "NUL.txt", "a\\b", "b:ads", "dir/", "COM2", "demo ", "short~1",
        ] {
            assert!(!portable(s), "{s}");
        }
        assert!(!revision("Refs"));
        let root = tempfile::tempdir()?;
        let dir = root.path().join("v1");
        fs::create_dir(&dir)?;
        fs::write(dir.join("ok"), "ok")?;
        let hash = Tree::digest(root.path(), "v1", None)?;
        let stage = tempfile::tempdir()?;
        assert_eq!(Tree::digest(root.path(), "v1", Some(stage.path()))?, hash);
        assert_eq!(fs::read_to_string(stage.path().join("ok"))?, "ok");
        fs::write(dir.join("ok"), "modified")?;
        assert_ne!(Tree::digest(root.path(), "v1", None)?, hash);
        fs::write(root.path().join("secret"), "canary")?;
        fs::hard_link(root.path().join("secret"), dir.join("other"))?;
        assert!(Tree::digest(root.path(), "v1", None).is_err());
        fs::remove_file(dir.join("other"))?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.path(), dir.join("loop"))?;
            assert!(Tree::digest(root.path(), "v1", None).is_err());
        }
        Ok(())
    }
}
