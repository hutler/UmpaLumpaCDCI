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
    let args: Vec<_> = std::env::args_os().collect();
    if args.len() == 3 && args[1] == "psina-stdio" {
        server::psina::serve(std::path::Path::new(&args[2])).await?;
        return Ok(std::process::ExitCode::SUCCESS);
    }
    cli::execute().await
}
