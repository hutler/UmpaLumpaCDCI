use crate::process_tree;
use std::{io, path::Path, process::Stdio, sync::Mutex};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    sync::mpsc,
};

/// Cancelling the owning task drops the process tree, even during log transfer.
pub async fn execute(
    argv: &[String],
    cwd: &Path,
    log: mpsc::Sender<String>,
) -> io::Result<Option<i32>> {
    execute_inner(argv, cwd, log, None)
        .await
        .map(|(code, _)| code)
}

/// Only built-in adapters can configure the process and filter its output.
pub(crate) trait Observer: Send {
    fn configure(&self, command: &mut Command);
    fn started(&mut self);
    fn observe(&mut self, line: &str) -> Option<String>;
}

pub(crate) async fn execute_inner(
    argv: &[String],
    cwd: &Path,
    log: mpsc::Sender<String>,
    mut observer: Option<&mut dyn Observer>,
) -> io::Result<(Option<i32>, bool)> {
    let Some((program, args)) = argv.split_first() else {
        return Err(io::Error::other("missing executable"));
    };
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Keep toolchain configuration (e.g. Visual Studio's INCLUDE and LIB).
    for (name, _) in std::env::vars_os() {
        let key = name.to_string_lossy().to_ascii_uppercase();
        if key.starts_with("SMELTER_") || key.starts_with("LODE_") {
            command.env_remove(name);
        }
    }

    if let Some(adapter) = observer.as_ref() {
        adapter.configure(&mut command);
    }
    let (mut child, tree) = process_tree::spawn(&mut command)?;
    if let Some(adapter) = observer.as_mut() {
        adapter.started();
    }
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let wait = async move {
        let result = child.wait().await?;
        // Even a successful command may leave descendants holding output pipes.
        drop(tree);
        Ok(result.code())
    };
    if let Some(adapter) = observer {
        let adapter = Mutex::new(adapter);
        let (code, out, err) = tokio::try_join!(
            wait,
            filtered(stdout, &log, &adapter),
            filtered(stderr, &log, &adapter)
        )?;
        Ok((code, out || err))
    } else {
        let (code, (), ()) = tokio::try_join!(wait, pipe(stdout, &log), pipe(stderr, &log))?;
        Ok((code, false))
    }
}

/// Keep streams separate and never expose raw provider output. An overlong
/// record is dropped in its entirety, including the tail after the limit.
async fn filtered(
    mut input: impl AsyncRead + Unpin,
    log: &mpsc::Sender<String>,
    observer: &Mutex<&mut dyn Observer>,
) -> io::Result<bool> {
    const LIMIT: usize = 64 * 1024;
    let mut bytes = [0; 8192];
    let mut line = Vec::new();
    let mut dropped = false;
    let mut incomplete = false;
    loop {
        let n = input.read(&mut bytes).await?;
        for &b in &bytes[..n] {
            if b == b'\n' {
                if !dropped {
                    emit(&line, observer, log).await?;
                }
                dropped = false;
                line.clear();
            } else if line.len() < LIMIT {
                line.push(b);
            } else {
                dropped = true;
                incomplete = true;
            }
        }
        if n == 0 {
            if !dropped && !line.is_empty() {
                emit(&line, observer, log).await?;
            }
            return Ok(incomplete);
        }
    }
}

async fn emit(
    line: &[u8],
    observer: &Mutex<&mut dyn Observer>,
    log: &mpsc::Sender<String>,
) -> io::Result<()> {
    let text = observer
        .lock()
        .map_err(|_| io::Error::other("accelerator observer failed"))?
        .observe(String::from_utf8_lossy(line).trim_end_matches('\r'));
    if let Some(mut text) = text {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        log.send(text)
            .await
            .map_err(|_| io::Error::other("log consumer disconnected"))?;
    }
    Ok(())
}

/// Bound each read even for programs that do not emit newlines. Preserve UTF-8
/// split across reads, and replace malformed bytes in non-UTF-8 tool output.
async fn pipe(mut input: impl AsyncRead + Unpin, log: &mpsc::Sender<String>) -> io::Result<()> {
    let mut bytes = [0; 8192];
    let mut carry = 0;
    loop {
        let n = input.read(&mut bytes[carry..]).await?;
        let end = n + carry;
        let mut upto = end;
        if n > 0 {
            // Only a trailing incomplete sequence is carried over, at most three bytes.
            for start in end.saturating_sub(3)..end {
                if std::str::from_utf8(&bytes[start..end])
                    .is_err_and(|e| e.valid_up_to() == 0 && e.error_len().is_none())
                {
                    upto = start;
                    break;
                }
            }
        }
        if upto > 0 {
            log.send(String::from_utf8_lossy(&bytes[..upto]).into_owned())
                .await
                .map_err(|_| io::Error::other("log consumer disconnected"))?;
        }
        if n == 0 {
            return Ok(());
        }
        bytes.copy_within(upto..end, 0);
        carry = end - upto;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{fs::File, time::Duration};
    use tokio::time::{sleep, timeout};

    pub(crate) fn fixture(name: &str) -> Vec<String> {
        vec![
            std::env::current_exe().unwrap().to_str().unwrap().into(),
            "--ignored".into(),
            "--nocapture".into(),
            "--exact".into(),
            format!("executor::tests::{name}"),
        ]
    }

    #[test]
    #[ignore = "runs inside the test process tree"]
    fn nonzero() {
        if !std::env::args().any(|arg| arg == "--exact") {
            return;
        }
        println!("output token");
        eprintln!("diagnostic token");
        std::process::exit(42);
    }

    #[test]
    #[ignore = "runs inside the test process tree"]
    fn parent() {
        if !std::env::args().any(|arg| arg == "--exact") {
            return;
        }
        let argv = fixture("hanging_child");
        std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .status()
            .unwrap();
    }

    #[test]
    #[ignore = "runs inside the test process tree"]
    fn hanging_child() {
        if !std::env::args().any(|arg| arg == "--exact") {
            return;
        }
        let file = File::create_new("child.lock").unwrap();
        file.lock().unwrap();
        println!("child ready");
        std::thread::sleep(Duration::from_secs(30));
    }

    #[tokio::test]
    async fn collects_output_and_nonzero_exit() {
        let dir = tempfile::tempdir().unwrap();
        let (log, mut rx) = mpsc::channel(32);
        let code = execute(&fixture("nonzero"), dir.path(), log).await.unwrap();
        assert_eq!(code, Some(42));
        let mut text = String::new();
        while let Some(part) = rx.recv().await {
            text.push_str(&part);
        }
        assert!(text.contains("output token") && text.contains("diagnostic token"));
    }

    #[tokio::test]
    async fn cancellation_kills_descendant_and_releases_lock() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_owned();
        let (log, mut rx) = mpsc::channel(32);
        let task =
            tokio::spawn(async move { execute(&fixture("parent"), &cwd, log).await.unwrap() });
        timeout(Duration::from_secs(10), async {
            let mut text = String::new();
            while !text.contains("child ready") {
                text.push_str(&rx.recv().await.expect("child not ready"));
            }
            let file = File::options()
                .read(true)
                .write(true)
                .open(dir.path().join("child.lock"))
                .unwrap();
            assert!(matches!(
                file.try_lock(),
                Err(std::fs::TryLockError::WouldBlock)
            ));
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            while file.try_lock().is_err() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("process tree failed to terminate");
    }

    #[tokio::test]
    async fn observer_discards_oversized_lines_without_exposing_fragments() {
        struct Sink;
        impl Observer for Sink {
            fn configure(&self, _: &mut Command) {}
            fn started(&mut self) {}
            fn observe(&mut self, line: &str) -> Option<String> {
                Some(line.into())
            }
        }
        let (log, mut rx) = mpsc::channel(8);
        let mut sink = Sink;
        let observer: Mutex<&mut dyn Observer> = Mutex::new(&mut sink);
        let bytes = format!(
            "{}private-tail\n{}☕\r\nlast",
            "x".repeat(65537),
            "y".repeat(8177)
        );
        assert!(filtered(bytes.as_bytes(), &log, &observer).await.unwrap());
        drop(log);
        assert_eq!(
            rx.recv().await.unwrap(),
            format!("{}☕\n", "y".repeat(8177))
        );
        assert_eq!(rx.recv().await.unwrap(), "last\n");
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn logs_preserve_split_multibyte_text_and_bound_binary_output() {
        let (log, mut rx) = mpsc::channel(32);
        let mut bytes = vec![b'x'; 8191];
        bytes.extend("こんにちは".as_bytes());
        bytes.extend([0xf0, b'x', 0xf0]);
        pipe(bytes.as_slice(), &log).await.unwrap();
        drop(log);
        let mut text = String::new();
        while let Some(part) = rx.recv().await {
            text.push_str(&part);
        }
        assert_eq!(text, String::from_utf8_lossy(&bytes));
    }
}
