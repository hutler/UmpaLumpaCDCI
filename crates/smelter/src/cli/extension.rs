use anyhow::{Result, ensure};
use clap::{Args, Subcommand};
use smelter_protocol::extensions::{self as ext, Change};
use std::path::{Path, PathBuf};

#[derive(Subcommand)]
pub(super) enum Operation {
    List,
    /// Probe the active version's handshake and cancellation without executing actions.
    Check {
        id: String,
    },
    Install(Package),
    Update(Package),
    Enable(Edit),
    Disable(Edit),
    /// Return to the previous activation recorded since 1.1.1, preserving all pinned versions.
    Rollback(Edit),
}
#[derive(Args)]
pub(super) struct Package {
    #[arg(long)]
    manifest: PathBuf,
    #[arg(long)]
    module: PathBuf,
    /// Expected digest obtained independently of the manifest.
    #[arg(long)]
    sha256: String,
    /// Approve execution and every permission in this manifest.
    #[arg(long)]
    confirm: bool,
}
#[derive(Args)]
pub(super) struct Edit {
    id: String,
    #[arg(long)]
    confirm: bool,
}
impl Operation {
    pub(super) async fn execute(&self, data: &Path) -> Result<()> {
        let value = match self {
            Self::List => serde_json::json!(ext::list(data)?),
            Self::Check { id } => ext::inspect(data, id).await?,
            Self::Install(pkg) | Self::Update(pkg) => {
                ensure!(
                    pkg.confirm,
                    "review extension permissions and pass --confirm"
                );
                ext::install(
                    data,
                    &pkg.manifest,
                    &pkg.module,
                    &pkg.sha256,
                    matches!(self, Self::Update(_)),
                )
                .await?
            }
            Self::Enable(edit) | Self::Disable(edit) | Self::Rollback(edit) => {
                ensure!(edit.confirm, "pass --confirm to change local extension");
                ext::configure(
                    data,
                    &edit.id,
                    match self {
                        Self::Enable(_) => Change::Enable,
                        Self::Disable(_) => Change::Disable,
                        _ => Change::Rollback,
                    },
                )?
            }
        };
        println!("{value}");
        Ok(())
    }
}
