//! Materialize only the verified payload. Steam scripts, session and logs
//! are never under ContentRoot. Hash filenames as well as file contents.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

const MAX_FILES: usize = 100_000;
const MAX_SIZE: u64 = 512 * 1024 * 1024 * 1024;

pub(super) fn valid(name: &str) -> bool {
    name.len() <= 1024
        && name.split('/').count() <= 64
        && name.split('/').all(|part| {
            let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
            !part.is_empty()
                && !part.ends_with(['.', ' '])
                && !part.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
                && !part.chars().any(char::is_control)
                && !matches!(
                    stem.as_str(),
                    "CON" | "AUX" | "PRN" | "NUL" | "CONIN$" | "CONOUT$"
                )
                && !["COM", "LPT"].iter().any(|prefix| {
                    stem.strip_prefix(prefix)
                        .is_some_and(|s| s.len() == 1 && s.as_bytes()[0].is_ascii_digit())
                })
        })
}

pub(super) fn stage(package: &Path, content: &Path, single: Option<&str>) -> Result<()> {
    fs::create_dir(content)?;
    if let Some(filename) = single {
        ensure!(
            valid(filename) && !filename.contains('/'),
            "invalid depot filename"
        );
        fs::rename(package, content.join(filename))?;
        return Ok(());
    }
    let mut zip = zip::ZipArchive::new(File::open(package)?)?;
    ensure!(
        (1..=MAX_FILES).contains(&zip.len()),
        "invalid ZIP entry count"
    );
    let mut seen = HashSet::new();
    let mut remaining = MAX_SIZE;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let name = std::str::from_utf8(entry.name_raw())?;
        let name = if entry.is_dir() {
            name.strip_suffix('/').context("invalid ZIP directory")?
        } else {
            name
        };
        ensure!(
            valid(name)
                && seen.insert(name.to_lowercase())
                && !entry.is_symlink()
                && !entry.encrypted(),
            "unsafe, duplicate or encrypted ZIP entry"
        );
        let target = content.join(name);
        if entry.is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        let size = entry.size();
        ensure!(
            entry.is_file() && size <= remaining,
            "invalid or oversized ZIP file"
        );
        remaining -= size;
        fs::create_dir_all(target.parent().context("missing parent")?)?;
        let mut file = File::create_new(target)?;
        ensure!(
            io::copy(&mut entry.by_ref().take(size + 1), &mut file)? == size,
            "incorrect ZIP size"
        );
    }
    Ok(())
}

pub(super) fn manifest(root: &Path) -> Result<(usize, String)> {
    ensure!(fs::symlink_metadata(root)?.is_dir(), "expected a directory");
    let mut stack = vec![root.to_owned()];
    let mut items = BTreeMap::new();
    let mut count = 0;
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir)? {
            count += 1;
            ensure!(count <= MAX_FILES * 2, "too many paths");
            let entry = entry?;
            let path = entry.path();
            let relative = path
                .strip_prefix(root)?
                .to_str()
                .context("invalid path encoding")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            ensure!(valid(&relative), "invalid content path");
            let meta = fs::symlink_metadata(&path)?;
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    meta.file_attributes() & 0x400 == 0,
                    "reparse point in game content"
                );
            }
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            ensure!(meta.is_file(), "unexpected link or device");
            let mut hash = Sha256::new();
            io::copy(&mut File::open(path)?, &mut hash)?;
            items.insert(relative, hex::encode(hash.finalize()));
        }
    }
    ensure!(!items.is_empty(), "empty depot");
    Ok((
        items.len(),
        hex::encode(Sha256::digest(serde_json::to_vec(&items)?)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_portable_relative_paths() {
        assert!(valid("Data/levels/Берег.bin"));
        for bad in [
            "./a",
            "../b",
            "c:/a",
            "data//file",
            "a\\b",
            "NUL.txt",
            "a.",
            "/root",
            "slot:ads",
        ] {
            assert!(!valid(bad));
        }
    }
}
