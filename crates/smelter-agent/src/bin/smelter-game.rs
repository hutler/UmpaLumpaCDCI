//! Command-line supervisor for a trusted game test in a fresh attempt directory.
#[cfg(windows)]
#[path = "../process_tree.rs"]
mod process_tree;
#[path = "game/report.rs"]
mod report;
#[path = "game/run.rs"]
mod run;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::PathBuf,
    process::ExitCode,
};
use tokio::process::Command;

#[derive(Parser)]
#[command(
    name = "smelter-game",
    version,
    about = "Build and test a game in a fresh working directory"
)]
struct Options {
    /// JSON manifest. All paths in it are relative to the current working directory.
    manifest: PathBuf,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Asset {
    File(String),
    Pinned { path: String, sha256: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    #[serde(default)]
    assets: Vec<Asset>,
    #[serde(default)]
    build: Vec<Vec<String>>,
    #[serde(default)]
    shaders: Vec<Vec<String>>,
    build_timeout_secs: Option<u64>,
    timeout_secs: Option<u64>,
    game: Vec<String>,
    package: String,
    engine: String,
    compiler: Option<String>,
    sdk: Option<String>,
    toolchain_file: Option<String>,
    dump_dir: Option<String>,
    gpu: Option<String>,
    driver: Option<String>,
    scene: String,
    camera: String,
    time_ms: u64,
    seed: u64,
    settings: String,
    warmup: u32,
    max_bytes: Option<u64>,
    max_frame_ms: Option<f64>,
    max_diff: Option<f64>,
}

fn command(argv: &[String]) -> Result<Command> {
    let (program, args) = argv.split_first().context("missing command")?;
    ensure!(!program.is_empty(), "empty executable");
    let mut cmd = Command::new(program);
    cmd.args(args);
    Ok(cmd)
}

impl Manifest {
    fn validate(&self) -> Result<()> {
        for argv in self.build.iter().chain(&self.shaders).chain([&self.game]) {
            command(argv)?;
        }
        for secs in [self.build_timeout_secs, self.timeout_secs]
            .into_iter()
            .flatten()
        {
            ensure!((1..=86400).contains(&secs), "invalid timeout");
        }
        ensure!(
            matches!(
                (&self.compiler, &self.sdk, &self.toolchain_file),
                (Some(_), Some(_), None) | (None, None, Some(_))
            ),
            "specify either compiler and sdk or toolchain_file"
        );
        for field in [
            &self.engine,
            &self.package,
            &self.scene,
            &self.camera,
            &self.settings,
        ]
        .into_iter()
        .chain(self.compiler.iter())
        .chain(self.sdk.iter())
        .chain(self.gpu.iter())
        .chain(self.driver.iter())
        {
            validate_field(field)?;
        }
        ensure!(
            self.max_diff.is_none_or(|v| (0.0..=1.0).contains(&v)),
            "invalid max_diff"
        );
        ensure!(
            self.max_frame_ms.is_none_or(|v| v > 0.0),
            "invalid max_frame_ms"
        );
        ensure!(self.warmup <= 1_000_000, "invalid warmup");
        ensure!(
            self.gpu.is_some() == self.driver.is_some(),
            "specify gpu and driver together"
        );
        for path in std::iter::once(&self.package).chain(&self.dump_dir) {
            ensure!(
                !path.split('/').any(|p| matches!(p, "" | "." | "..")
                    || p.ends_with(['.', ' '])
                    || p.contains(['\\', ':'])),
                "invalid package or dump path"
            );
        }
        Ok(())
    }

    fn game_command(&self) -> Result<Command> {
        let mut cmd = command(&self.game)?;
        cmd.env("SMELTER_GAME_SCENE", &self.scene)
            .env("SMELTER_GAME_CAMERA", &self.camera)
            .env("SMELTER_GAME_TIME_MS", self.time_ms.to_string())
            .env("SMELTER_GAME_SEED", self.seed.to_string())
            .env("SMELTER_GAME_SETTINGS", &self.settings)
            .env("SMELTER_GAME_WARMUP", self.warmup.to_string());
        Ok(cmd)
    }

    async fn prepare(&self) -> Result<()> {
        for asset in &self.assets {
            let path = match asset {
                Asset::File(path) | Asset::Pinned { path, .. } => path,
            };
            let metadata =
                fs::symlink_metadata(path).with_context(|| format!("asset missing: {path}"))?;
            ensure!(
                metadata.is_file() && metadata.len() > 0,
                "invalid or empty asset: {path}"
            );
            if let Asset::Pinned { sha256, .. } = asset {
                ensure!(digest(path)? == *sha256, "asset checksum mismatch: {path}");
            }
        }
        for (stage, commands) in [("build", &self.build), ("shaders", &self.shaders)] {
            for (index, argv) in commands.iter().enumerate() {
                eprintln!("smelter-game: {stage} step {}", index + 1);
                let result =
                    run::execute(command(argv)?, self.build_timeout_secs.unwrap_or(600)).await?;
                ensure!(result.passed(), "{stage} {}", result.message);
            }
        }
        Ok(())
    }
}

fn validate_field(field: &str) -> Result<()> {
    ensure!(
        !field.trim().is_empty() && field.len() <= 512 && !field.chars().any(char::is_control),
        "invalid test metadata"
    );
    Ok(())
}

fn digest(path: &str) -> Result<String> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && metadata.len() > 0,
        "expected a nonempty file: {path}"
    );
    let mut hash = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<ExitCode> {
    #[cfg(unix)]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|s| s == "__smelter-stage-watch")
    {
        return run::watch();
    }
    let options = Options::parse();
    let mut manifest = vec![];
    File::open(options.manifest)?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut manifest)?;
    ensure!(manifest.len() <= 1024 * 1024, "manifest exceeds 1 MiB");
    let mut plan: Manifest = serde_json::from_slice(&manifest)?;
    plan.validate()?;
    plan.prepare().await?;
    report::read_toolchain(&mut plan)?;
    report::require_fresh_outputs(plan.dump_dir.as_deref())?;
    let hash = digest(&plan.package).context("cannot identify game package")?;
    eprintln!("smelter-game: package SHA-256 {hash}");
    let mut result = run::execute(plan.game_command()?, plan.timeout_secs.unwrap_or(30)).await?;
    report::collect_dump(plan.dump_dir.as_deref(), &mut result)?;
    ensure!(
        digest(&plan.package)? == hash,
        "package changed while running"
    );
    report::write(&plan, &hash, &result)?;
    eprintln!("smelter-game: {} ({})", result.status, result.message);
    Ok(if result.passed() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
