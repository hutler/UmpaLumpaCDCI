mod cli;
mod config;
mod deployment;
mod server;

fn main() -> anyhow::Result<std::process::ExitCode> {
    if smelter_protocol::extensions::worker_mode() {
        return Ok(if smelter_protocol::extensions::worker().is_ok() {
            std::process::ExitCode::SUCCESS
        } else {
            std::process::ExitCode::FAILURE
        });
    }
    start()
}

#[tokio::main]
async fn start() -> anyhow::Result<std::process::ExitCode> {
    cli::execute().await
}
