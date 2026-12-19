//! Source profile for an operator-owned, content-addressed store.
//! Resolving a ref reads only an index. The agent never opens a mutable ref.
use super::{SOURCE_LIMIT, TIMEOUT, Tree, metadata, portable, read};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    path::Path,
    time::Instant,
};

pub fn snapshot_revision(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f'))
}

pub fn snapshot_binding(binding: &str) -> Option<(&str, &str)> {
    let (project, fingerprint) = binding.strip_prefix("snapshot:")?.split_once(':')?;
    (!project.is_empty()
        && project.len() <= 128
        && project
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        && snapshot_revision(fingerprint))
    .then_some((project, fingerprint))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    version: u8,
    files: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    bytes: usize,
    sha256: String,
}

pub(super) fn index(root: &Path, id: &str) -> Result<Tree> {
    ensure!(snapshot_revision(id), "invalid index ID");
    let dir = root.join("indexes");
    ensure!(metadata(&dir)?.is_dir(), "invalid index directory");
    let bytes = read(&dir.join(id), 512 * 1024)?;
    ensure!(hex::encode(Sha256::digest(&bytes)) == id, "index mismatch");
    let index: Index = serde_json::from_slice(&bytes)?;
    ensure!(
        index.version == 1 && (1..=1024).contains(&index.files.len()),
        "unsupported snapshot index"
    );
    let mut tree = Tree {
        entries: 0,
        remaining: SOURCE_LIMIT,
        files: BTreeMap::new(),
    };
    // Reject case aliases at every level, including directory names. A file
    // must not shadow any directory even on case-sensitive filesystems.
    let mut paths = BTreeMap::new();
    for entry in index.files {
        ensure!(
            entry.path.len() <= 4096 && snapshot_revision(&entry.sha256),
            "invalid snapshot record"
        );
        let mut path = String::new();
        for (depth, part) in entry.path.split('/').enumerate() {
            ensure!(
                depth <= 32 && part.len() <= 255 && portable(part),
                "invalid snapshot path"
            );
            if depth > 0 {
                path.push('/');
            }
            path.push_str(part);
            let dir = path != entry.path;
            if let Some((previous, was_dir)) =
                paths.insert(path.to_ascii_lowercase(), (path.clone(), dir))
            {
                ensure!(
                    dir && was_dir && path == previous,
                    "ambiguous snapshot path"
                );
            }
            ensure!(paths.len() <= 1024, "too many snapshot entries");
        }
        tree.remaining = tree
            .remaining
            .checked_sub(entry.bytes)
            .context("snapshot too large")?;
        let mut digest = [0; 32];
        hex::decode_to_slice(&entry.sha256, &mut digest)?;
        tree.files.insert(entry.path, (entry.bytes, digest));
    }
    Ok(tree)
}

pub(super) fn materialize(root: &Path, id: &str, expected: &str, stage: &Path) -> Result<()> {
    let started = Instant::now();
    let tree = index(root, id)?;
    ensure!(tree.hash() == expected, "snapshot tree mismatch");
    let objects = root.join("objects");
    ensure!(metadata(&objects)?.is_dir(), "invalid object directory");
    for (name, (size, digest)) in tree.files {
        let bytes = read(&objects.join(hex::encode(digest)), size)?;
        ensure!(
            bytes.len() == size && Sha256::digest(&bytes)[..] == digest,
            "snapshot object mismatch"
        );
        let dest = stage.join(name);
        fs::create_dir_all(dest.parent().context("missing stage")?)?;
        File::create_new(dest)?.write_all(&bytes)?;
        ensure!(started.elapsed() < TIMEOUT, "snapshot timeout");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reject_unsafe_or_oversized_indexes_before_staging() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::create_dir(root.join("indexes"))?;
        let digest = "0".repeat(64);
        let write = |files: Vec<serde_json::Value>| -> Result<String> {
            let bytes = serde_json::to_vec(&json!({"version":1,"files":files}))?;
            let id = hex::encode(Sha256::digest(&bytes));
            fs::write(root.join("indexes").join(&id), bytes)?;
            Ok(id)
        };
        let file = |path: &str, bytes: usize| json!({"path":path,"bytes":bytes,"sha256":digest});
        let id = write(vec![file("ok", SOURCE_LIMIT)])?;
        assert!(index(root, &id).is_ok());
        fs::write(root.join("indexes").join(&id), "{}")?;
        assert!(index(root, &id).is_err());
        for path in [
            "../secret",
            "a//b",
            "A/con.TXT",
            ".Git/config",
            "/etc",
            "a/b.",
            "C:/file",
        ] {
            assert!(index(root, &write(vec![file(path, 1)])?).is_err());
        }
        for files in [
            vec![file("a", 1), file("a/b", 1)],
            vec![file("a/b", 1), file("A/c", 1)],
            vec![file("a", 1), file("a", 1)],
            vec![file("a", SOURCE_LIMIT), file("b", 1)],
            vec![file(&format!("{}a", "d/".repeat(33)), 1)],
            (0..1024).map(|i| file(&format!("dir/{i}"), 0)).collect(),
        ] {
            assert!(index(root, &write(files)?).is_err());
        }
        assert!(snapshot_binding(&format!("snapshot:project:{digest}")).is_some());
        assert!(snapshot_binding(&format!("snapshot:../unsafe:{digest}")).is_none());
        Ok(())
    }
}
