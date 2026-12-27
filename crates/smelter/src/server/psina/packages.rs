//! Digest index for the single, serialized F14 stdio process. No session,
//! permission, file contents or file descriptor survives a request here.
//! The caller authorizes every chunk and checks the current channel first.
use super::fresh;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs::{File, Metadata},
    io::{Read, Seek, SeekFrom},
    path::Path,
    time::SystemTime,
};

const CHUNK: usize = 8192;
const REGION: usize = 1024 * 1024;
const MAX_FILES: usize = 8;
const HOT_REGIONS: usize = 4;
type Hash = [u8; 32];

#[derive(PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    inode: (u64, u64, i64, i64),
    #[cfg(windows)]
    created: SystemTime,
}

fn stamp(meta: Metadata) -> Result<Stamp> {
    ensure!(meta.is_file(), "expected package file");
    Ok(Stamp {
        size: meta.len(),
        modified: meta.modified()?,
        #[cfg(unix)]
        inode: {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
        },
        #[cfg(windows)]
        created: meta.created()?,
    })
}

struct Index {
    sha: String,
    stamp: Stamp,
    regions: Vec<Hash>,
    hot: VecDeque<(usize, Vec<Hash>)>,
}

#[derive(Default)]
pub(super) struct Packages {
    files: VecDeque<Index>,
    #[cfg(test)]
    bytes_read: u64,
}

impl Packages {
    pub(super) fn clear(&mut self) {
        self.files.clear();
    }

    fn read_at(&mut self, f: &mut File, offset: u64, buf: &mut [u8]) -> Result<()> {
        f.seek(SeekFrom::Start(offset))?;
        f.read_exact(buf)?;
        #[cfg(test)]
        {
            self.bytes_read += buf.len() as u64;
        }
        Ok(())
    }

    // Both levels refer to the same bytes as the verified whole-file hash.
    // Keep one digest per MiB and only a few windows of per-chunk digests.
    fn index(&mut self, f: &mut File, sha: &str, stamp: Stamp, deadline: i64) -> Result<Index> {
        let mut whole = Sha256::new();
        let mut regions = Vec::new();
        let mut buf = vec![0; stamp.size.min(REGION as u64) as usize];
        let mut offset = 0;
        while offset < stamp.size {
            fresh(deadline)?;
            let n = (stamp.size - offset).min(REGION as u64) as usize;
            self.read_at(f, offset, &mut buf[..n])?;
            whole.update(&buf[..n]);
            regions.push(Sha256::digest(&buf[..n]).into());
            offset += n as u64;
        }
        ensure!(
            hex::encode(whole.finalize()) == sha,
            "package digest mismatch"
        );
        Ok(Index {
            sha: sha.to_owned(),
            stamp,
            regions,
            hot: VecDeque::new(),
        })
    }

    fn digest(&mut self, f: &mut File, index: &mut Index, start: u64) -> Result<Hash> {
        let region = usize::try_from(start / REGION as u64)?;
        let at = (start % REGION as u64) as usize / CHUNK;
        if let Some((_, hashes)) = index.hot.iter().find(|(id, _)| *id == region) {
            return Ok(hashes[at]);
        }
        let pos = start - start % REGION as u64;
        let mut buf = vec![0; (index.stamp.size - pos).min(REGION as u64) as usize];
        self.read_at(f, pos, &mut buf)?;
        let digest: Hash = Sha256::digest(&buf).into();
        ensure!(digest == index.regions[region], "package changed");
        let hashes: Vec<Hash> = buf
            .chunks(CHUNK)
            .map(|b| Sha256::digest(b).into())
            .collect();
        let hash = hashes[at];
        index.hot.push_front((region, hashes));
        index.hot.truncate(HOT_REGIONS);
        Ok(hash)
    }

    pub(super) fn read(
        &mut self,
        path: &Path,
        sha: &str,
        size: i64,
        offset: u64,
        deadline: i64,
    ) -> Result<Vec<u8>> {
        fresh(deadline)?;
        let size = u64::try_from(size)?;
        ensure!(offset <= size, "offset");
        let mut file = File::open(path).context("package unavailable")?;
        let before = stamp(file.metadata()?)?;
        ensure!(
            before.size == size && stamp(path.symlink_metadata()?)? == before,
            "package changed"
        );
        let mut index = match self
            .files
            .iter()
            .position(|i| i.sha == sha && i.stamp == before)
        {
            Some(pos) => self.files.remove(pos).context("missing index")?,
            None => {
                self.files.retain(|i| i.sha != sha);
                self.index(&mut file, sha, before, deadline)?
            }
        };
        // An unaligned request spans at most two authenticated chunks.
        let end = (offset + CHUNK as u64).min(size);
        let mut start = offset - offset % CHUNK as u64;
        let mut out = Vec::with_capacity((end - offset) as usize);
        let mut buf = [0; CHUNK];
        while start < end && offset < end {
            let expected = self.digest(&mut file, &mut index, start)?;
            let n = (size - start).min(CHUNK as u64) as usize;
            self.read_at(&mut file, start, &mut buf[..n])?;
            let actual: Hash = Sha256::digest(&buf[..n]).into();
            ensure!(actual == expected, "package chunk changed");
            out.extend_from_slice(
                &buf[offset.saturating_sub(start) as usize..n.min((end - start) as usize)],
            );
            start += n as u64;
        }
        ensure!(
            stamp(file.metadata()?)? == index.stamp
                && stamp(path.symlink_metadata()?)? == index.stamp,
            "package changed"
        );
        fresh(deadline)?;
        self.files.push_front(index);
        self.files.truncate(MAX_FILES);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::Write,
        time::{Instant, UNIX_EPOCH},
    };
    fn until() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
            + 5000
    }
    fn stream(size: usize) -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("qa");
        let data = vec![42; REGION];
        let mut file = File::create(&path)?;
        let mut hash = Sha256::new();
        for i in (0..size).step_by(REGION) {
            let buf = &data[..(size - i).min(REGION)];
            hash.update(buf);
            file.write_all(buf)?;
        }
        drop(file);
        let sha = hex::encode(hash.finalize());
        let mut packages = Packages::default();
        let now = Instant::now();
        let mut result = Sha256::new();
        for offset in (0..size).step_by(CHUNK) {
            let buf = packages.read(&path, &sha, size as i64, offset as u64, until())?;
            assert_eq!(buf.len(), CHUNK.min(size - offset));
            result.update(buf);
        }
        assert_eq!(hex::encode(result.finalize()), sha);
        assert_eq!(packages.bytes_read, 3 * size as u64);
        println!(
            "F14 package={} read={} elapsed={:?}",
            size,
            packages.bytes_read,
            now.elapsed()
        );
        assert!(
            packages
                .read(&path, &sha, size as i64, size as u64, until())?
                .is_empty()
        );
        fs::remove_file(path)?;
        Ok(())
    }

    #[test]
    fn linear_reads() -> Result<()> {
        stream(131_073)?;
        stream(2 * REGION + 31)
    }

    #[test]
    #[ignore = "run explicitly with --release on a local disk"]
    fn large_package() -> Result<()> {
        stream(512 * REGION)
    }

    #[test]
    fn interleaved_readers_and_disconnect() -> Result<()> {
        // The stdio owner serializes requests from independent sessions.
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("shared");
        let data: Vec<_> = (0..CHUNK * 10).map(|i| (i % 251) as u8).collect();
        fs::write(&path, &data)?;
        let sha = hex::encode(Sha256::digest(&data));
        let size = data.len() as i64;
        let mut packages = Packages::default();
        for i in 0..10 {
            for start in [i * CHUNK, (9 - i) * CHUNK] {
                let part = packages.read(&path, &sha, size, start as u64, until())?;
                assert_eq!(part, data[start..start + CHUNK]);
            }
        }
        assert_eq!(packages.bytes_read, 4 * size as u64);
        packages.read(&path, &sha, size, 0, until())?;
        fs::remove_file(&path)?;
        assert!(
            packages
                .read(&path, &sha, size, CHUNK as u64, until())
                .is_err()
        );
        assert_eq!(dir.path().read_dir()?.count(), 0);
        Ok(())
    }

    #[test]
    fn validate_each_slice_and_bound_cache() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("blob");
        let mut packages = Packages::default();
        let bytes: Vec<_> = (0..REGION + CHUNK).map(|i| (i % 251) as u8).collect();
        let size = bytes.len() as i64;
        let sha = hex::encode(Sha256::digest(&bytes));
        fs::write(&path, &bytes)?;
        for off in [REGION - 27, 0, 1, CHUNK, REGION, CHUNK, 27] {
            let out = packages.read(&path, &sha, size, off as u64, until())?;
            assert_eq!(out, bytes[off..off + CHUNK]);
        }
        assert!(packages.read(&path, &sha, size, 1, 0).is_err());
        assert!(
            packages
                .read(&path, &sha, size, size as u64 + 1, until())
                .is_err()
        );
        assert!(packages.read(&path, &sha, size - 1, 0, until()).is_err());
        let mut changed = bytes.clone();
        changed[0] ^= 1;
        fs::write(&path, &changed)?;
        // Force a stamp collision. Cached metadata alone must never authorize bytes.
        packages.files[0].stamp = stamp(fs::metadata(&path)?)?;
        assert!(packages.read(&path, &sha, size, 0, until()).is_err());
        assert!(packages.read(&path, &sha, size, 0, until()).is_err());
        for i in 0..MAX_FILES + 2 {
            let data = [i as u8; 7];
            fs::write(&path, data)?;
            let sha = hex::encode(Sha256::digest(data));
            assert_eq!(packages.read(&path, &sha, 7, 0, until())?, data);
        }
        assert_eq!(packages.files.len(), MAX_FILES);
        packages.clear();
        assert!(packages.files.is_empty());
        Ok(())
    }
}
