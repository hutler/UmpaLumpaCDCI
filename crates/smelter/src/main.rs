mod cli;
mod config;
mod server;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    cli::execute().await
}
