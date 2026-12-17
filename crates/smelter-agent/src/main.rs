mod credentials;
mod executor;
mod process_tree;
mod session;

use anyhow::{Context, Result};
use clap::Parser;
use std::{path::PathBuf, time::Duration};

/// Run one trusted Smelter job at a time over an outgoing TLS connection.
#[derive(Parser)]
#[command(version)]
struct Options {
    /// Origin of the Smelter server.
    #[arg(long, default_value = "https://localhost:7443")]
    server: String,
    /// PEM certificate of the server or its issuing CA.
    #[arg(long)]
    ca: PathBuf,
    /// Private directory for agent.json and per-attempt workspaces.
    #[arg(long, default_value = ".smelter-agent")]
    data_dir: PathBuf,
    /// File containing a one-time registration token. Required on first startup.
    #[arg(long)]
    token_file: Option<PathBuf>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let options = Options::parse();
    let agent = credentials::Agent::load(&options).await?;
    let work = options.data_dir.join("work");
    std::fs::create_dir_all(&work).context("cannot create agent workspace")?;
    tokio::select! {
        _ = async {
            loop {
                if let Err(err) = session::connect(&agent, &work).await {
                    eprintln!("Session lost: {err:#}. Reconnecting in 1s.");
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        } => unreachable!(),
        result = shutdown() => Ok(result?),
    }
}

async fn shutdown() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! {
            _ = term.recv() => Ok(()),
            result = tokio::signal::ctrl_c() => result,
        }
    }
    #[cfg(windows)]
    tokio::signal::ctrl_c().await
}
