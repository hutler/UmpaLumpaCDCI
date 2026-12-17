use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use reqwest::{Certificate, Client, RequestBuilder, Url};
use serde::de::DeserializeOwned;
use smelter_protocol::{LogChunk, Run, StartRun, Token};
use uuid::Uuid;

#[derive(Parser)]
#[command(version, about = "Smelter build server and command-line client")]
struct Cli {
    /// Server directory, or a client copy containing cert.pem and admin.token
    #[arg(
        long,
        global = true,
        default_value = ".smelter",
        env = "SMELTER_DATA_DIR"
    )]
    data_dir: PathBuf,
    /// HTTPS address for client commands
    #[arg(
        long,
        global = true,
        default_value = "https://localhost:7443",
        env = "SMELTER_SERVER"
    )]
    server: Url,
    /// Print JSON. With logs --follow, stream one JSON object per chunk.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Create a certificate, private key and administrator token
    Init {
        /// Additional DNS name or IP address for the server certificate
        #[arg(long, default_value = "localhost")]
        host: String,
    },
    /// Start the HTTPS server
    Serve {
        #[arg(long, default_value = "127.0.0.1:7443")]
        listen: SocketAddr,
    },
    /// Issue a single-use agent registration token
    Token {
        /// Write to a new file instead of stdout
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Queue a command. Arguments after -- go to the program verbatim.
    Run {
        #[arg(last = true, required = true, num_args=1.., value_name="PROGRAM [ARGS]")]
        command: Vec<String>,
    },
    /// Show a single run
    Status { id: Uuid },
    /// List recent runs
    List,
    /// Read output from the beginning of a run
    Logs {
        id: Uuid,
        /// Stream until the run ends
        #[arg(long, short)]
        follow: bool,
    },
    /// Cancel a queued or running command
    Cancel { id: Uuid },
}

pub async fn execute() -> Result<()> {
    let args = Cli::parse();
    match &args.action {
        Action::Init { host } => {
            crate::server::init(&args.data_dir, host)?;
            if args.json {
                println!("{}", serde_json::json!({"data_dir": args.data_dir}));
            } else {
                println!("Initialized {}", args.data_dir.display());
            }
            return Ok(());
        }
        Action::Serve { listen } => return crate::server::serve(&args.data_dir, *listen).await,
        _ => {}
    }
    let api = Api::new(&args.data_dir, args.server)?;
    let run: Run = match args.action {
        Action::Token { out } => {
            let token: Token = response(api.post("tokens")).await?;
            match out {
                Some(path) => {
                    save_token(&path, &token.token)?;
                    if args.json {
                        println!("{}", serde_json::json!({"out": path}));
                    }
                }
                None if args.json => println!("{}", serde_json::to_string(&token)?),
                None => println!("{}", token.token),
            }
            return Ok(());
        }
        Action::Run { command } => response(api.post("runs").json(&StartRun { command })).await?,
        Action::Cancel { id } => response(api.post(&format!("runs/{id}/cancel"))).await?,
        Action::Status { id } => api.status(id).await?,
        Action::Logs { id, follow } => return api.logs(id, follow, args.json).await,
        Action::List => {
            let runs: Vec<Run> = response(api.get("runs")).await?;
            if args.json {
                println!("{}", serde_json::to_string(&runs)?);
            } else {
                for run in &runs {
                    display_run(run);
                }
            }
            return Ok(());
        }
        Action::Init { .. } | Action::Serve { .. } => unreachable!(),
    };
    if args.json {
        println!("{}", serde_json::to_string(&run)?);
    } else {
        display_run(&run);
    }
    Ok(())
}

fn display_run(run: &Run) {
    print!("{}  {:?}", run.run_id, run.status);
    if let Some(code) = run.exit_code {
        print!("  exit={code}");
    }
    if let Some(reason) = &run.reason {
        print!("  {reason:?}");
    }
    println!("  {:?}", run.command);
}

fn save_token(path: &Path, token: &str) -> Result<()> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("Cannot create token file {}", path.display()))?;
    writeln!(file, "{token}")?;
    Ok(())
}

struct Api {
    client: Client,
    base: String,
    bearer: String,
}

impl Api {
    fn new(dir: &Path, server: Url) -> Result<Self> {
        ensure!(
            server.scheme() == "https"
                && server.path() == "/"
                && server.query().is_none()
                && server.fragment().is_none()
                && server.username().is_empty()
                && server.password().is_none(),
            "--server must be an HTTPS origin"
        );
        let cert = fs::read(dir.join("cert.pem"))
            .context("Cannot read cert.pem. Check --data-dir or run init.")?;
        let bearer =
            fs::read_to_string(dir.join("admin.token")).context("Cannot read admin.token")?;
        let client = Client::builder()
            .https_only(true)
            .tls_built_in_root_certs(false)
            .add_root_certificate(Certificate::from_pem(&cert)?)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            client,
            base: format!("{server}api/v1"),
            bearer: bearer.trim().to_owned(),
        })
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.client
            .get(format!("{}/{path}", self.base))
            .bearer_auth(&self.bearer)
    }

    fn post(&self, path: &str) -> RequestBuilder {
        self.client
            .post(format!("{}/{path}", self.base))
            .bearer_auth(&self.bearer)
    }

    async fn status(&self, id: Uuid) -> Result<Run> {
        response(self.get(&format!("runs/{id}"))).await
    }

    async fn logs(&self, id: Uuid, follow: bool, json: bool) -> Result<()> {
        let mut offset = 0;
        let mut text = String::new();
        loop {
            // Check status first. Even the last poll must drain any output
            // committed immediately before the terminal status.
            let finished = !follow || self.status(id).await?.status.is_terminal();
            loop {
                let chunk: LogChunk =
                    response(self.get(&format!("runs/{id}/log?offset={offset}"))).await?;
                if json && !follow {
                    text.push_str(&chunk.text);
                    if chunk.eof {
                        println!("{}", serde_json::to_string(&LogChunk { text, ..chunk })?);
                        return Ok(());
                    }
                } else if json {
                    if !chunk.text.is_empty() || finished {
                        println!("{}", serde_json::to_string(&chunk)?);
                    }
                } else {
                    print!("{}", chunk.text);
                }
                io::stdout().flush()?;
                ensure!(
                    chunk.eof || chunk.next > offset,
                    "Log offset did not advance"
                );
                offset = chunk.next;
                if chunk.eof {
                    break;
                }
            }
            if finished {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
    }
}

async fn response<T: DeserializeOwned>(request: RequestBuilder) -> Result<T> {
    let response = request.send().await?;
    if !response.status().is_success() {
        bail!("HTTP {}: {}", response.status(), response.text().await?);
    }
    Ok(response.json().await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_preserves_flags_and_spaces() {
        let args =
            Cli::try_parse_from(["smelter", "run", "--", "build", "--json", "a b", ""]).unwrap();
        assert!(!args.json);
        let Action::Run { command } = args.action else {
            panic!()
        };
        assert_eq!(command, ["build", "--json", "a b", ""]);
        assert!(Cli::try_parse_from(["smelter", "run", "--"]).is_err());
    }

    #[test]
    fn secret_files_are_never_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("token");
        save_token(&path, "first").unwrap();
        assert!(save_token(&path, "second").is_err());
        assert_eq!(fs::read_to_string(path).unwrap().trim(), "first");
    }
}
