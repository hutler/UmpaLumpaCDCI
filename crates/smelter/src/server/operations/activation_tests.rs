use super::*;
use std::sync::Arc;
use tokio::sync::Notify;

#[test]
fn temporary_creation_errors_omit_the_staging_path() -> Result<()> {
    let root = tempfile::tempdir()?;
    let missing = root.path().join("private-server");
    let error = tempfile::tempdir_in(missing)
        .map_err(temp_error)
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert!(!error.to_string().contains("private-server"));
    Ok(())
}

#[tokio::test]
async fn close_waits_for_writer_already_returning_to_the_pool() -> Result<()> {
    let root = tempfile::tempdir()?;
    let staged = root.path().join("staged");
    fs::create_dir(&staged)?;
    let returning = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    // Hold the final transaction's connection between SQLx's closed check
    // and its asynchronous ping. No scheduling or timing assumptions.
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .after_release({
            let returning = returning.clone();
            let resume = resume.clone();
            move |_, _| {
                let resume = resume.clone();
                returning.notify_one();
                Box::pin(async move {
                    resume.notified().await;
                    Ok(true)
                })
            }
        })
        .connect_lazy_with(
            SqliteConnectOptions::new()
                .filename(staged.join("smelter.db"))
                .create_if_missing(true),
        );
    pool.begin().await?.commit().await?;
    returning.notified().await;
    let (closed, ()) = tokio::join!(biased; close_writer(&pool), async { resume.notify_one() });
    closed?;
    assert!(pool.is_closed());
    assert_eq!(pool.size(), 0);
    fs::rename(staged, root.path().join("final"))?;
    Ok(())
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{os::windows::fs::OpenOptionsExt, time::Duration};

    #[test]
    fn directory_is_visible_only_after_the_locked_file_is_released() -> Result<()> {
        let root = tempfile::tempdir()?;
        let from = root.path().join("stage");
        let to = root.path().join("data");
        fs::create_dir(&from)?;
        let db = from.join("smelter.db");
        fs::write(&db, "verified")?;
        let mut locked = Some(File::options().read(true).share_mode(0).open(db)?);
        rename_new(&from, &to, |_| {
            assert!(!to.exists());
            assert!(from.is_dir());
            drop(locked.take().unwrap());
        })?;
        assert!(locked.is_none());
        assert_eq!(fs::read(to.join("smelter.db"))?, b"verified");
        rename_new(&to, &from, |_| panic!("unexpected retry without a lock"))?;
        Ok(())
    }

    #[test]
    fn permanent_locks_return_original_os_error_with_bounded_wait() -> Result<()> {
        let root = tempfile::tempdir()?;
        let from = root.path().join("stage");
        let to = root.path().join("data");
        fs::create_dir(&from)?;
        let db = from.join("smelter.db");
        fs::write(&db, "verified")?;
        // FILE_FLAG_BACKUP_SEMANTICS permits opening the directory itself.
        for (path, flags, code) in [(&db, 0, 5), (&from, 0x02000000, 32)] {
            let _lock = File::options()
                .read(true)
                .share_mode(0)
                .custom_flags(flags)
                .open(path)?;
            let mut waited = Duration::ZERO;
            let err = rename_new(&from, &to, |d| waited += d).unwrap_err();
            assert_eq!(
                err.downcast_ref::<io::Error>().unwrap().raw_os_error(),
                Some(code)
            );
            assert_eq!(waited, Duration::from_millis(620));
            assert!(from.is_dir());
            assert!(!to.exists());
        }
        Ok(())
    }

    #[test]
    fn concurrent_destination_creation_stops_the_retry() -> Result<()> {
        let root = tempfile::tempdir()?;
        let from = root.path().join("stage");
        fs::create_dir(&from)?;
        let db = from.join("smelter.db");
        fs::write(&db, "verified")?;
        for dir in [false, true] {
            let to = root.path().join(if dir { "directory" } else { "file" });
            let mut lock = Some(File::options().read(true).share_mode(0).open(&db)?);
            let err = rename_new(&from, &to, |_| {
                drop(lock.take().unwrap());
                if dir {
                    fs::create_dir(&to).unwrap();
                } else {
                    fs::write(&to, "unrelated").unwrap();
                }
            })
            .unwrap_err();
            assert_eq!(err.to_string(), "destination must be new");
            if dir {
                assert!(fs::read_dir(to)?.next().is_none());
            } else {
                assert_eq!(fs::read(to)?, b"unrelated");
            }
            assert_eq!(fs::read(&db)?, b"verified");
        }
        Ok(())
    }

    #[tokio::test]
    async fn locked_source_is_reported_at_the_copy_step_without_a_path() -> Result<()> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("private-source");
        let input = source.join("data");
        let target = root.path().join("private-target");
        fs::create_dir_all(&input)?;
        fs::write(source.join("manifest.json"), b"{}")?;
        let file = input.join("private-file");
        fs::write(&file, "private-content")?;
        let _lock = File::options().read(true).share_mode(0).open(file)?;
        let hash = hex::encode(Sha256::digest(b"{}"));
        let error = restore(&target, &source, &hash).await.unwrap_err();
        assert_eq!(error.to_string(), "restore: copy payload");
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().raw_os_error(),
            Some(32)
        );
        assert!(!format!("{error:#}").contains("private-"));
        assert!(!target.exists());
        Ok(())
    }
}
