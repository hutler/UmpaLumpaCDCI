//! Offline retention for trusted workspaces. A receipt outside the workspace
//! binds a completed transfer to a directory, not just its reusable pathname.
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::Path, time::SystemTime};

#[derive(clap::Subcommand)]
pub enum Action {
    /// Inspect completed workspaces while this agent is stopped. Default: keep everything.
    Cleanup {
        /// Keep the N most recently completed attempts (including failed commands).
        #[arg(long)]
        keep_last: Option<usize>,
        /// Remove oldest eligible attempts only until measured work bytes reach this target.
        #[arg(long, requires = "keep_last")]
        max_work_bytes: Option<u64>,
        /// Require the work inventory and selection to match this preview's plan_id.
        #[arg(long, requires = "apply")]
        expect_plan: Option<String>,
        /// Actually remove eligible workspaces. Omitting this flag is a dry run.
        #[arg(long, requires = "keep_last", conflicts_with = "dry_run")]
        apply: bool,
        /// Explicitly request a preview.
        #[arg(long)]
        dry_run: bool,
    },
}

fn plain(path: &Path) -> Result<fs::Metadata> {
    let m = path.symlink_metadata()?;
    ensure!(!m.is_symlink(), "symbolic link");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(m.file_attributes() & 0x400 == 0, "reparse point");
    }
    Ok(m)
}

pub fn identity(dir: &Path) -> Result<String> {
    let m = plain(dir)?;
    ensure!(m.is_dir(), "expected directory");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(format!("{}:{}:{:?}", m.dev(), m.ino(), m.created().ok()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            GetFileInformationByHandle,
        };
        let f = fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dir)?;
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // SAFETY: the live directory handle and output buffer outlive the call.
        if unsafe { GetFileInformationByHandle(f.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: the successful call initialized the structure.
        let i = unsafe { info.assume_init() };
        Ok(format!(
            "{}:{}:{}:{}:{}",
            i.dwVolumeSerialNumber,
            i.nFileIndexHigh,
            i.nFileIndexLow,
            i.ftCreationTime.dwHighDateTime,
            i.ftCreationTime.dwLowDateTime
        ))
    }
}

const RECEIPTS: &str = "work-complete";

pub fn complete(work: &Path, id: &str, owner: &str) -> Result<()> {
    ensure!(identity(&work.join(id))? == owner, "workspace replaced");
    let receipts = work.parent().context("missing parent")?.join(RECEIPTS);
    if !receipts.try_exists()? {
        fs::create_dir(&receipts)?;
    }
    ensure!(plain(&receipts)?.is_dir(), "invalid receipt directory");
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(receipts.join(id))?;
    f.write_all(owner.as_bytes())?;
    Ok(())
}

// A metadata fingerprint detects a stale preview without hashing large build
// outputs. It never replaces the lock, ownership check or private data root.
fn size(dir: &Path, mut fingerprint: Option<&mut Sha256>) -> Result<u64> {
    let mut bytes = 0u64;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    let device = plain(dir.parent().context("missing work directory")?)?.dev();
    let mut stack = vec![dir.to_owned()];
    while let Some(path) = stack.pop() {
        let meta = plain(&path)?;
        if meta.is_dir() {
            #[cfg(unix)]
            ensure!(meta.dev() == device, "mounted directory");
            let begin = stack.len();
            for child in fs::read_dir(&path)? {
                stack.push(child?.path());
            }
            if fingerprint.is_some() {
                stack[begin..].sort_unstable();
            }
        } else {
            ensure!(meta.is_file(), "special file");
            // Unix permits unlinking open files. Respect cooperative locks
            // there too, and skip unreadable files on both platforms.
            let file = fs::File::open(&path)?;
            file.try_lock_shared()?;
            file.unlock()?;
            bytes = bytes.saturating_add(meta.len());
        }
        if let Some(hash) = fingerprint.as_deref_mut() {
            let name = path.strip_prefix(dir)?.as_os_str().as_encoded_bytes();
            hash.update(name.len().to_le_bytes());
            hash.update(name);
            hash.update([u8::from(meta.is_dir())]);
            hash.update(meta.len().to_le_bytes());
            hash.update(format!("{:?}", meta.modified().ok()));
        }
    }
    Ok(bytes)
}

#[derive(Serialize)]
struct Entry {
    name: String,
    bytes: Option<u64>,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(skip)]
    completed: Option<SystemTime>,
    #[serde(skip)]
    fingerprint: Option<[u8; 32]>,
}

fn receipt(work: &Path, receipts: &Path, name: &str) -> Result<SystemTime> {
    ensure!(
        name.len() == 36
            && name
                .bytes()
                .enumerate()
                .all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) {
                    c == b'-'
                } else {
                    c.is_ascii_hexdigit()
                }),
        "unknown attempt"
    );
    let path = receipts.join(name);
    let meta = plain(&path)?;
    ensure!(meta.is_file() && meta.len() <= 256, "invalid receipt");
    ensure!(
        fs::read_to_string(path)? == identity(&work.join(name))?,
        "wrong owner"
    );
    Ok(meta.modified()?)
}

#[derive(Default)]
struct Usage {
    measured: u64,
    unknown: usize,
}

impl Usage {
    fn account(&mut self, bytes: Option<u64>) {
        match bytes {
            Some(n) => self.measured = self.measured.saturating_add(n),
            None => self.unknown += 1,
        }
    }

    fn total(&self) -> Option<u64> {
        (self.unknown == 0).then_some(self.measured)
    }
}

// Read metadata only. Never return cache keys, .ready contents (URLs), local
// paths or error messages that could disclose a source or a credential.
fn cache_usage(root: &Path) -> Usage {
    let mut usage = Usage::default();
    let mut dir = root.to_path_buf();
    for component in ["cache", "trusted"] {
        dir.push(component);
        if matches!(dir.symlink_metadata(), Err(err) if err.kind() == std::io::ErrorKind::NotFound)
        {
            return usage;
        }
        if !plain(&dir).is_ok_and(|m| m.is_dir()) {
            usage.account(None);
            return usage;
        }
    }
    match fs::read_dir(dir) {
        Ok(items) => {
            for item in items {
                usage.account(item.ok().and_then(|i| size(&i.path(), None).ok()));
            }
        }
        Err(_) => usage.account(None),
    }
    usage
}

fn measure_work(path: &Path) -> Result<(u64, [u8; 32])> {
    let mut hash = Sha256::new();
    if let Ok(owner) = identity(path) {
        hash.update(owner);
    }
    let bytes = size(path, Some(&mut hash))?;
    Ok((bytes, hash.finalize().into()))
}

fn inventory(work: &Path, records: &Path) -> Result<(Vec<Entry>, Usage)> {
    let mut usage = Usage::default();
    let mut entries = Vec::new();
    for child in fs::read_dir(work)? {
        let child = child?;
        let name = child.file_name().to_string_lossy().into_owned();
        let completed = receipt(work, records, &name).ok();
        let (bytes, fingerprint) = measure_work(&child.path()).ok().unzip();
        usage.account(bytes);
        let state = if completed.is_none() {
            "unmanaged_or_incomplete"
        } else if bytes.is_none() {
            "unsafe_or_unreadable"
        } else {
            "retained"
        };
        entries.push(Entry {
            name,
            bytes,
            state,
            reason: None,
            completed,
            fingerprint,
        });
    }
    entries.sort_by(|a, b| b.completed.cmp(&a.completed).then(a.name.cmp(&b.name)));
    Ok((entries, usage))
}

fn select(
    entries: &mut [Entry],
    measured: u64,
    keep_last: Option<usize>,
    limit: Option<u64>,
) -> (u64, u64) {
    let mut protected = 0u64;
    let mut eligible = 0u64;
    for (index, entry) in entries.iter_mut().enumerate().rev() {
        let bytes = entry.bytes.unwrap_or_default();
        if entry.state != "retained" || index < keep_last.unwrap_or(usize::MAX) {
            protected = protected.saturating_add(bytes);
            if entry.state == "retained" {
                entry.reason = Some(if keep_last.is_some() {
                    "keep_last"
                } else {
                    "no_policy"
                });
            }
        } else if limit.is_some_and(|target| measured.saturating_sub(eligible) <= target) {
            entry.reason = Some("within_budget");
        } else {
            eligible = eligible.saturating_add(bytes);
            entry.state = "candidate";
        }
    }
    (protected, eligible)
}

fn plan_id(entries: &[Entry], keep: Option<usize>, limit: Option<u64>) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(&(keep, limit))?);
    for entry in entries {
        hash.update(serde_json::to_vec(&(
            entry,
            entry.completed,
            entry.fingerprint,
        ))?);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn remove(work: &Path, records: &Path, entry: &Entry) -> Result<()> {
    let path = work.join(&entry.name);
    ensure!(
        receipt(work, records, &entry.name).ok() == entry.completed,
        "ownership changed"
    );
    let (bytes, fingerprint) = measure_work(&path)?;
    ensure!(
        Some(bytes) == entry.bytes && Some(fingerprint) == entry.fingerprint,
        "contents changed"
    );
    fs::remove_dir_all(path)?;
    fs::remove_file(records.join(&entry.name))?;
    Ok(())
}

pub fn run(
    root: &Path,
    Action::Cleanup {
        keep_last,
        max_work_bytes,
        expect_plan,
        apply,
        ..
    }: Action,
) -> Result<()> {
    ensure!(plain(root)?.is_dir(), "invalid data directory");
    let lock_path = root.join("agent.lock");
    ensure!(
        plain(&lock_path)?.is_file(),
        "expected an existing agent.lock"
    );
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock_path)?;
    lock.try_lock()
        .context("agent data directory already in use. Stop the agent first")?;
    let work = root.join("work");
    ensure!(plain(&work)?.is_dir(), "invalid work directory");
    let records = root.join(RECEIPTS);
    if records.symlink_metadata().is_ok() {
        ensure!(plain(&records)?.is_dir(), "invalid receipt directory");
    }
    let (mut entries, usage) = inventory(&work, &records)?;
    let (protected, eligible) = select(&mut entries, usage.measured, keep_last, max_work_bytes);
    let id = plan_id(&entries, keep_last, max_work_bytes)?;
    ensure!(
        expect_plan.is_none_or(|expected| expected == id),
        "cleanup plan changed. Review a new dry run before applying"
    );
    let cache = cache_usage(root);
    let available = crate::workspace::available_bytes(&work);
    let measured_at_ms = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_millis();

    let mut failed = false;
    let mut removed = 0u64;
    if apply {
        for entry in entries.iter_mut().rev().filter(|e| e.state == "candidate") {
            match remove(&work, &records, entry) {
                Ok(()) => {
                    entry.state = "removed";
                    removed = removed.saturating_add(entry.bytes.unwrap_or_default());
                }
                Err(err) => {
                    failed = true;
                    entry.state = "error";
                    eprintln!("{}: {err}", entry.name);
                }
            }
        }
    }
    let budget = max_work_bytes.map(|target| {
        let remaining = usage
            .measured
            .saturating_sub(if apply { removed } else { eligible });
        let over = remaining.saturating_sub(target);
        let status = if failed {
            "error"
        } else if usage.unknown > 0 {
            "unknown"
        } else if over > 0 {
            "protected"
        } else {
            "met"
        };
        serde_json::json!({"status":status,"max_work_bytes":target,
            "remaining_measured_bytes":remaining,"remaining_over_bytes":over})
    });
    println!(
        "{}",
        serde_json::json!({"dry_run":!apply,"keep_last":keep_last,"measured_bytes":usage.measured,
        "eligible_bytes":eligible,"entries":entries,"plan_id":id,"budget":budget,
        "work":{"total_bytes":usage.total(),"measured_bytes":usage.measured,
            "unknown_entries":usage.unknown,"protected_bytes":protected,"removed_bytes":removed},
        "cache_trusted":{"total_bytes":cache.total(),"measured_bytes":cache.measured,
            "unknown_entries":cache.unknown},
        "volume":{"available_bytes":available,"measured_at_ms":measured_at_ms}})
    );
    // On Unix a concurrent fork can briefly keep the file description alive
    // after close. Release the lock before another cleanup can be invoked.
    lock.unlock()?;
    ensure!(!failed, "some workspaces could not be removed");
    Ok(())
}

#[test]
fn retry_after_exclusive_lock() -> Result<()> {
    let root = tempfile::tempdir()?;
    let work = root.path().join("work");
    let id = "77777777-7777-4777-8777-777777777777";
    let dir = work.join(id);
    fs::create_dir_all(&dir)?;
    fs::write(root.path().join("agent.lock"), [])?;
    let file = fs::File::create(dir.join("locked"))?;
    file.set_len(1)?; // A zero-byte workspace is already within a zero-byte budget.
    file.try_lock()?;
    complete(&work, id, &identity(&dir)?)?;
    let clean = || {
        run(
            root.path(),
            Action::Cleanup {
                keep_last: Some(0),
                max_work_bytes: Some(0),
                expect_plan: None,
                apply: true,
                dry_run: false,
            },
        )
    };
    clean()?;
    assert!(dir.join("locked").exists());
    file.unlock()?;
    drop(file);
    clean()?;
    assert!(!dir.exists());
    for _ in 0..10 {
        clean()?;
    }
    Ok(())
}
