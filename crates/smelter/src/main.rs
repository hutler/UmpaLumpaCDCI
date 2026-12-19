mod cli;
mod config;
mod deployment;
mod server;

#[tokio::main]
async fn main() -> anyhow::Result<std::process::ExitCode> {
    cli::execute().await
}
