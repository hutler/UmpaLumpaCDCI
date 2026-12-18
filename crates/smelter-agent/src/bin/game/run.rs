use anyhow::Result;
use std::{
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::{process::Command, time::timeout};

pub struct Outcome {
    pub status: &'static str,
    // Only fixed strings and integers here. Used directly in JUnit.
    pub message: String,
}

impl Outcome {
    pub fn passed(&self) -> bool {
        self.status == "passed"
    }

    fn from_exit(exit: ExitStatus) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if let Some(signal) = exit.signal() {
                return Self {
                    status: "crash",
                    message: format!("signal {signal}"),
                };
            }
        }
        let code = exit.code().expect("process exited without signal");
        let status = if exit.success() {
            "passed"
        } else if cfg!(windows) && (0x80000000..=0xcfffffff).contains(&(code as u32)) {
            "crash"
        } else {
            "failed"
        };
        Self {
            status,
            message: format!("exit code {code}"),
        }
    }
}

// The agent's outer process group cannot kill a nested Unix process group.
// Its dedicated leader therefore watches a pipe owned only by this runner.
// Even SIGKILL of the runner closes the pipe and tears down the whole stage.
#[cfg(unix)]
pub fn watch() -> Result<std::process::ExitCode> {
    use std::io::Read;
    // SAFETY: only act as the leader of our own fresh group.
    anyhow::ensure!(
        unsafe { libc::getpgrp() } == std::process::id() as i32,
        "not group leader"
    );
    let _ = std::io::stdin().read_exact(&mut [0]);
    // SAFETY: group zero denotes the caller's own process group.
    unsafe {
        libc::killpg(0, libc::SIGKILL);
    }
    Ok(std::process::ExitCode::FAILURE)
}

pub async fn execute(mut command: Command, seconds: u64) -> Result<Outcome> {
    command.stdin(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    let (mut child, tree) = crate::process_tree::spawn(&mut command)?;
    #[cfg(unix)]
    let (mut child, mut tree) = {
        let guard = Command::new(std::env::current_exe()?)
            .arg("__smelter-stage-watch")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .process_group(0)
            .spawn()?;
        let id = guard.id().expect("newly spawned guard");
        (command.process_group(id as i32).spawn()?, guard)
    };
    let result = timeout(Duration::from_secs(seconds), child.wait()).await;
    #[cfg(windows)]
    drop(tree);
    #[cfg(unix)]
    {
        // wait() closes the child's stdin, waking the watchdog.
        tree.wait().await?;
    }
    match result {
        Ok(exit) => Ok(Outcome::from_exit(exit?)),
        Err(_) => {
            child.wait().await?;
            Ok(Outcome {
                status: "timeout",
                message: format!("timeout after {seconds}s"),
            })
        }
    }
}
