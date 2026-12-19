//! Offline retention for trusted workspaces. A receipt outside the workspace
//! binds a completed transfer to a directory, not just its reusable pathname.
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{fs, io::Write, path::Path, time::SystemTime};

#[derive(clap::Subcommand)]
pub enum Action {
    /// Inspect completed workspaces while this agent is stopped. Default: keep everything.
    Cleanup {
        /// Keep the N most recently completed attempts (including failed commands).
        #[arg(long)]
        keep_last: Option<usize>,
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

fn size(dir: &Path) -> Result<u64> {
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
            for child in fs::read_dir(path)? {
                stack.push(child?.path());
            }
        } else {
            ensure!(meta.is_file(), "special file");
            // Unix permits unlinking open files. Respect cooperative locks
            // there too, and skip unreadable files on both platforms.
            let file = fs::File::open(path)?;
            file.try_lock_shared()?;
            file.unlock()?;
            bytes = bytes.saturating_add(meta.len());
        }
    }
    Ok(bytes)
}

#[derive(Serialize)]
struct Entry {
    name: String,
    bytes: Option<u64>,
    state: &'static str,
    #[serde(skip)]
    completed: Option<SystemTime>,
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

pub fn run(
    root: &Path,
    Action::Cleanup {
        keep_last, apply, ..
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
    let mut entries = Vec::new();
    for child in fs::read_dir(&work)? {
        let child = child?;
        let name = child.file_name().to_string_lossy().into_owned();
        let completed = receipt(&work, &records, &name).ok();
        let bytes = size(&child.path()).ok();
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
            completed,
        });
    }
    entries.sort_by(|a, b| b.completed.cmp(&a.completed).then(a.name.cmp(&b.name)));
    let mut failed = false;
    let mut eligible = 0u64;
    for e in entries.iter_mut().skip(keep_last.unwrap_or(usize::MAX)) {
        if e.state != "retained" {
            continue;
        }
        eligible = eligible.saturating_add(e.bytes.unwrap_or_default());
        e.state = "candidate";
        if !apply {
            continue;
        }
        let path = work.join(&e.name);
        // Only a directory created by this agent, still in the same private
        // directory, with no links anywhere in its tree, can be removed.
        let remove = || -> Result<()> {
            ensure!(
                receipt(&work, &records, &e.name).ok() == e.completed,
                "ownership changed"
            );
            ensure!(Some(size(&path)?) == e.bytes, "contents changed");
            fs::remove_dir_all(path)?;
            fs::remove_file(records.join(&e.name))?;
            Ok(())
        };
        match remove() {
            Ok(()) => e.state = "removed",
            Err(err) => {
                failed = true;
                e.state = "error";
                eprintln!("{}: {err}", e.name);
            }
        }
    }
    let bytes = entries
        .iter()
        .filter_map(|e| e.bytes)
        .fold(0u64, u64::saturating_add);
    println!(
        "{}",
        serde_json::json!({"dry_run":!apply,"keep_last":keep_last,"measured_bytes":bytes,
        "eligible_bytes":eligible,"entries":entries})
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
    file.try_lock()?;
    complete(&work, id, &identity(&dir)?)?;
    let clean = || {
        run(
            root.path(),
            Action::Cleanup {
                keep_last: Some(0),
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
