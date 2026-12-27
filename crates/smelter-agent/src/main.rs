mod accelerator;
mod artifacts;
mod cleanup;
mod credentials;
mod executor;
mod extension;
mod isolation;
mod process_tree;
mod reconnect;
mod session;
mod uba;
mod workspace;

use anyhow::{Context, Result};
use clap::Parser;
use std::path::PathBuf;

/// Run one Smelter job at a time over an outgoing TLS connection.
#[derive(Parser)]
#[command(version)]
struct Options {
    #[command(subcommand)]
    action: Option<cleanup::Action>,
    /// Origin of the Smelter server.
    #[arg(long, default_value = "https://localhost:7443")]
    server: String,
    /// PEM certificate of the server or its issuing CA.
    #[arg(long)]
    ca: Option<PathBuf>,
    /// Private directory for agent.json and per-attempt workspaces.
    #[arg(long, global = true, default_value = ".smelter-agent")]
    data_dir: PathBuf,
    /// Print local accelerator capabilities as JSON, without connecting or building.
    #[arg(long)]
    probe_accelerators: bool,
    /// Use the M10 worker listener. Read a temporary session from --token-file.
    #[arg(long, requires = "token_file")]
    managed: bool,
    /// PSina worker Ed25519 key, PKCS#8 DER, outside all workspaces.
    #[arg(long, requires = "managed", required_if_eq("managed", "true"))]
    worker_key: Option<PathBuf>,
    /// File containing a one-time registration token. Required on first startup.
    #[arg(long)]
    token_file: Option<PathBuf>,
    /// Scheduling label, such as build or test. Repeat for multiple labels.
    #[arg(long)]
    label: Vec<String>,
    /// Installed tool or SDK and its exact version, e.g. --tool unreal=5.6.
    #[arg(long, value_parser = parse_tool)]
    tool: Vec<(String, String)>,
    /// Advertise a usable GPU to the scheduler.
    #[arg(long)]
    gpu: bool,
    /// Cap advertised RAM in MiB.
    #[arg(long)]
    memory_mb: Option<u64>,
    /// Dedicated isolated agent. Use a preloaded Linux image pinned by digest.
    #[arg(long, value_parser = isolation::image)]
    isolation_image: Option<String>,
}

fn parse_tool(value: &str) -> Result<(String, String), String> {
    let (name, version) = value.split_once('=').ok_or("expected NAME=VERSION")?;
    if name.trim().is_empty() || version.trim().is_empty() {
        return Err("expected NAME=VERSION".into());
    }
    Ok((name.into(), version.into()))
}

fn main() -> Result<std::process::ExitCode> {
    if smelter_protocol::extensions::worker_mode() {
        return Ok(if smelter_protocol::extensions::worker().is_ok() {
            std::process::ExitCode::SUCCESS
        } else {
            std::process::ExitCode::FAILURE
        });
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|s| s == "__smelter-sync")
    {
        workspace::sync_worker()?;
    } else {
        run()?;
    }
    Ok(std::process::ExitCode::SUCCESS)
}

#[tokio::main(flavor = "current_thread")]
async fn run() -> Result<()> {
    let options = Options::parse();
    if options.probe_accelerators {
        anyhow::ensure!(
            options.action.is_none() && options.isolation_image.is_none(),
            "probe requires a trusted agent and no other action"
        );
        let profiles = accelerator::profiles(options.data_dir).await?;
        println!("{}", serde_json::to_string(&profiles)?);
        return Ok(());
    }
    if let Some(action) = options.action {
        return cleanup::run(&options.data_dir, action);
    }
    options.ca.as_ref().context("missing --ca")?;
    std::fs::create_dir_all(&options.data_dir)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(options.data_dir.join("agent.lock"))?;
    lock.try_lock()
        .context("agent data directory already in use")?;
    let agent = credentials::Agent::load(&options).await?;
    let worker = workspace::Worker::new(&options, agent.transfers.clone())?;
    tokio::select! {
        result = reconnect::run(&agent, &worker) => result,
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
