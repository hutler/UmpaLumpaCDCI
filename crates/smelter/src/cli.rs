mod deploy;
mod extension;
mod history;
mod integration;
mod mcp;
mod steam;
mod wait;

use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use reqwest::{Certificate, Client, RequestBuilder, Url};
use serde::de::DeserializeOwned;
use smelter_protocol::{LogChunk, Pipeline, Run, StartRun, Token};
use uuid::Uuid;

/// Select a local credential. Only the server determines its actual rights.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum Role {
    Reader,
    Operator,
    Publisher,
    Admin,
}

impl Role {
    fn credential(self) -> &'static str {
        match self {
            Self::Reader => "reader.token",
            Self::Operator => "operator.token",
            Self::Publisher => "publisher.token",
            Self::Admin => "admin.token",
        }
    }
}

#[derive(Parser)]
#[command(version, about = "Smelter build server and command-line client")]
struct Cli {
    /// Server directory, or a client copy containing cert.pem and a suitable token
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
    /// Use only this role's token from the data directory. MCP defaults to reader.
    #[arg(long, global = true, value_enum)]
    role: Option<Role>,
    /// Print JSON. With logs --follow, stream one JSON object per chunk.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Manage local administrator-approved extension packages.
    Extension {
        #[command(subcommand)]
        operation: extension::Operation,
    },
    /// Check a local server directory without starting services or contacting sources.
    Doctor(crate::server::doctor::Options),
    /// Inspect, drain or resume a registered agent (admin only). last_seen_ms is UTC Unix time in milliseconds or null if unknown.
    Agent {
        id: Uuid,
        #[arg(value_enum, default_value_t=AgentMode::Status)]
        mode: AgentMode,
    },
    /// Validate a local PSina integration profile and optional exact build reference.
    IntegrationCheck {
        #[arg(long)]
        profile: PathBuf,
        #[arg(long)]
        link: Option<PathBuf>,
        /// Compare one installation and proposed F14 bindings with --data-dir/projects.json.
        #[arg(long, conflicts_with = "link")]
        bindings: Option<PathBuf>,
    },
    /// Validate local projects.json and project YAML without scheduling work.
    CheckProjects {
        /// Also contact configured Git and Lode sources to resolve revisions.
        #[arg(long)]
        resolve: bool,
    },
    /// Show online slots, recent offline agents and why each queued job is waiting.
    /// last_seen_ms is UTC Unix time in milliseconds or null if unknown.
    Queue,
    /// Inspect extension pins and the impact of disabling modules (administrator only).
    ExtensionOverview,
    /// Audit a stopped server's artifact files. Only unreferenced verified blobs can be removed.
    ArtifactStorage {
        /// Explicitly audit a stopped M10 installation after synchronization.
        #[arg(long)]
        psina: bool,
        /// Remove candidates from a previously reviewed plan.
        #[arg(long, requires = "expect_plan")]
        apply: bool,
        /// Exact plan_id from a preview on this server.
        #[arg(long, requires = "apply")]
        expect_plan: Option<String>,
    },
    /// Make a verified offline backup of a stopped server.
    Backup {
        /// Take a fenced, offline snapshot of a linked installation.
        #[arg(long)]
        psina: bool,
        #[arg(long)]
        out: PathBuf,
        /// Abort if the copied files exceed this budget.
        #[arg(long)]
        max_bytes: Option<u64>,
    },
    /// Restore into a new data directory, revoke credentials and stop pending work.
    Restore {
        /// Restore linked history into quarantine. Requires PSina recovery acknowledgement.
        #[arg(long)]
        psina: bool,
        #[arg(long)]
        from: PathBuf,
        /// Trusted manifest digest reported by backup.
        #[arg(long)]
        sha256: String,
    },
    /// Replace all server role tokens and revoke agent and enrollment tokens offline.
    RotateTokens {
        /// Rotate local credentials on a synchronized M10 installation.
        #[arg(long)]
        psina: bool,
        #[arg(long)]
        confirm: bool,
    },
    /// Dedicated SteamPipe publisher. Requires --role publisher or admin.
    Steam {
        #[command(subcommand)]
        operation: steam::Operation,
    },
    /// Explicit multi-target QA delivery on a dedicated publisher.
    Deploy {
        #[command(subcommand)]
        operation: deploy::Operation,
    },
    /// Show active delivery channels and assignment history.
    Channels {
        #[arg(value_parser = project_name)]
        project: String,
        #[command(flatten)]
        page: history::Page,
    },
    /// Download the exact package linked to a channel assignment.
    Fetch {
        assignment: Uuid,
        #[arg(long)]
        out: PathBuf,
    },
    /// Create a certificate, private key and administrator token
    Init {
        /// Additional DNS name or IP address for the server certificate
        #[arg(long, default_value = "localhost")]
        host: String,
    },
    /// Start the HTTPS server
    Serve {
        /// Reject first accelerated submissions until a schema 9 backup is verified.
        #[arg(long)]
        block_accelerator_migration: bool,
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
    /// Wait for a run or pipeline. Only success returns exit code 0.
    Wait {
        id: Uuid,
        /// The identifier refers to an entire pipeline.
        #[arg(long)]
        pipeline: bool,
        /// Stop waiting after this many seconds. Does not cancel the build.
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        timeout_secs: Option<u32>,
    },
    /// List runs, newest first.
    List(history::Page),
    /// Read output for one run from the beginning or a saved byte offset
    Logs {
        id: Uuid,
        /// Start at a UTF-8 byte boundary, such as next from a previous log chunk.
        #[arg(long, default_value_t = 0)]
        offset: u64,
        /// Stream until the run ends
        #[arg(long, short)]
        follow: bool,
    },
    /// Cancel a queued or running command
    Cancel { id: Uuid },
    /// List projects configured by the server operator.
    Projects,
    /// Start a server-configured project from its current sources.
    Start {
        #[arg(value_parser = project_name)]
        project: String,
        /// Explicitly allow a publication in a project configured for it.
        #[arg(long)]
        confirm_publish: bool,
    },
    /// Read all structured diagnostics for one run.
    Diagnostics { id: Uuid },
    /// Read a verified game report and its baseline comparison.
    Game { id: Uuid },
    /// Read grouped compiler and engine errors for one run.
    Errors { id: Uuid },
    /// Compare a run's inputs to a successful baseline.
    Changes { id: Uuid },
    /// Read test results for one run.
    Tests { id: Uuid },
    /// Read metrics for one run.
    Metrics { id: Uuid },
    /// Ask the configured model for a hypothesis. This uses the server's model budget.
    Ask { id: Uuid, question: String },
    /// Validate accelerator policy and print the project ID offline, without fetching sources.
    AcceleratorProject {
        #[arg(default_value = "smelter.yml")]
        file: PathBuf,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, value_name = "NAME=VALUE")]
        param: Vec<String>,
    },
    /// Resolve all sources, freeze the plan, and enqueue its jobs.
    Pipeline {
        #[arg(default_value = "smelter.yml")]
        file: PathBuf,
        /// Pipeline file stem for a multi-pipeline project.
        #[arg(long)]
        name: Option<String>,
        #[arg(long, value_name = "NAME=VALUE")]
        param: Vec<String>,
        /// Show the resolved plan without contacting Smelter.
        #[arg(long)]
        dry_run: bool,
    },
    /// Show saved pipelines.
    Pipelines {
        #[command(flatten)]
        page: history::Page,
        #[arg(long, value_parser = project_name)]
        project: Option<String>,
    },
    /// Inspect a local Lode workspace, history, locks and optionally a shelf.
    LodeInspect {
        #[arg(long)]
        workspace: PathBuf,
        #[arg(long)]
        url: String,
        #[arg(long)]
        shelf: Option<u64>,
    },
    /// Show the snapshot and all job attempts for a pipeline.
    Details { id: Uuid },
    /// Start a new pipeline with exactly the original snapshot.
    Retry {
        id: Uuid,
        /// Confirm that the state of external publications was checked.
        #[arg(long)]
        confirm_publish: bool,
    },
    /// List artifacts of a single run, including SHA-256 digests.
    Artifacts { id: Uuid },
    /// Download a verified artifact without overwriting an existing file.
    Download {
        #[arg(value_name = "RUN_ID")]
        id: Uuid,
        path: String,
        #[arg(long, value_name = "FILE")]
        out: PathBuf,
    },
    /// Serve MCP over standard I/O. Use --role operator or publisher to enable writes.
    Mcp,
}

fn project_name(name: &str) -> std::result::Result<String, &'static str> {
    if crate::config::identifier(name) {
        Ok(name.to_owned())
    } else {
        Err("expected a registered project name with letters, digits, _ or -")
    }
}

impl Cli {
    fn client_role(&self) -> Result<Role> {
        if matches!(self.action, Action::Mcp) {
            ensure!(
                self.role != Some(Role::Admin),
                "MCP cannot use the administrator credential"
            );
            return Ok(self.role.unwrap_or(Role::Reader));
        }
        if let Some(role) = self.role {
            return Ok(role);
        }
        // Keep M1/M2 CLI defaults. Only an explicit role enables a delegated writer.
        Ok(match self.action {
            Action::List(_)
            | Action::Wait { .. }
            | Action::Queue
            | Action::Status { .. }
            | Action::Logs { .. }
            | Action::Details { .. }
            | Action::Pipelines { .. }
            | Action::Projects
            | Action::Diagnostics { .. }
            | Action::Game { .. }
            | Action::Channels { .. }
            | Action::Fetch { .. }
            | Action::Errors { .. }
            | Action::Changes { .. }
            | Action::Tests { .. }
            | Action::Metrics { .. }
            | Action::Artifacts { .. }
            | Action::Download { .. }
                if self.data_dir.join("reader.token").try_exists()? =>
            {
                Role::Reader
            }
            _ => Role::Admin,
        })
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum AgentMode {
    Status,
    Drain,
    Resume,
}

pub async fn execute() -> Result<std::process::ExitCode> {
    let args = Cli::parse();
    if let Action::IntegrationCheck {
        profile,
        link,
        bindings,
    } = &args.action
    {
        return Ok(integration::check(
            profile,
            link.as_deref(),
            bindings.as_deref(),
            &args.data_dir,
        ));
    }
    if let Action::Wait {
        id,
        pipeline,
        timeout_secs,
    } = args.action
    {
        let api = Api::new(&args.data_dir, args.server.clone(), args.client_role()?)?;
        return wait::execute(&api, id, pipeline, timeout_secs, args.json).await;
    }
    // Keep the largest command futures off the Windows main thread stack.
    let json = args.json;
    if let Err(error) = Box::pin(execute_command(args)).await {
        if json && error.is::<smelter_db::MaintenanceDenied>() {
            println!(
                "{}",
                serde_json::json!({
                    "version":1,"ok":false,"code":"psina_maintenance_required",
                    "message":smelter_db::MaintenanceDenied.to_string()
                })
            );
        }
        return Err(error);
    }
    Ok(std::process::ExitCode::SUCCESS)
}

async fn execute_command(args: Cli) -> Result<()> {
    use crate::server::operations;
    match &args.action {
        Action::Extension { operation } => {
            return Box::pin(operation.execute(&args.data_dir)).await;
        }
        Action::Doctor(options) => {
            return options.run(&args.data_dir, args.json).await;
        }
        Action::CheckProjects { resolve } => {
            return crate::server::projects::check_projects(&args.data_dir, *resolve, args.json)
                .await;
        }
        Action::ArtifactStorage {
            apply,
            expect_plan,
            psina,
        } => {
            println!(
                "{}",
                Box::pin(operations::audit_artifacts(
                    &args.data_dir,
                    *apply,
                    expect_plan.as_deref(),
                    *psina,
                ))
                .await?
            );
            return Ok(());
        }
        Action::Backup {
            out,
            max_bytes,
            psina,
        } => {
            println!(
                "{}",
                Box::pin(operations::create_backup(
                    &args.data_dir,
                    out,
                    *max_bytes,
                    *psina
                ))
                .await?
            );
            return Ok(());
        }
        Action::Restore {
            from,
            sha256,
            psina,
        } => {
            println!(
                "{}",
                Box::pin(operations::restore_backup(
                    &args.data_dir,
                    from,
                    sha256,
                    *psina
                ))
                .await?
            );
            return Ok(());
        }
        Action::RotateTokens { confirm, psina } => {
            ensure!(
                *confirm,
                "rotate-tokens revokes all access and requires --confirm"
            );
            println!("{}", operations::rotate(&args.data_dir, *psina).await?);
            return Ok(());
        }
        Action::Init { host } => {
            crate::server::init(&args.data_dir, host)?;
            if args.json {
                println!("{}", serde_json::json!({"data_dir": args.data_dir}));
            } else {
                println!("Initialized {}", args.data_dir.display());
            }
            return Ok(());
        }
        Action::Serve {
            listen,
            block_accelerator_migration,
        } => {
            return Box::pin(crate::server::serve(
                &args.data_dir,
                *listen,
                *block_accelerator_migration,
            ))
            .await;
        }
        Action::LodeInspect {
            workspace,
            url,
            shelf,
        } => {
            let result = smelter_protocol::lode::inspect(workspace, url, *shelf)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            return Ok(());
        }
        Action::AcceleratorProject { file, name, param } => {
            let project = crate::config::accelerator_id(file, name.as_deref(), param)?;
            if args.json {
                println!("{}", serde_json::json!({"project":project}));
            } else {
                println!("{project}");
            }
            return Ok(());
        }
        Action::Pipeline {
            file,
            name,
            param,
            dry_run,
        } => {
            let plan = crate::config::load(file, name.as_deref(), param)?;
            if *dry_run {
                if plan.jobs.values().any(|job| job.accelerator.is_some()) {
                    eprintln!(
                        "Accelerated plan requires server schema 10. Verify a schema 9 backup before the first submission."
                    );
                }
                println!("{}", serde_json::to_string_pretty(&plan)?);
                return Ok(());
            }
            let role = args.client_role()?;
            let api = Api::new(&args.data_dir, args.server, role)?;
            let pipeline: Pipeline = response(api.post("pipelines").json(&plan)).await?;
            return display_pipeline(&pipeline, args.json);
        }
        _ => {}
    }
    if matches!(
        args.action,
        Action::Deploy {
            operation: deploy::Operation::Export
        }
    ) {
        return deploy::export(&args.data_dir);
    }
    if let Action::Deploy {
        operation: deploy::Operation::Check { probe, catalog },
    } = &args.action
    {
        return deploy::check::run(&args.data_dir, *probe, catalog.as_deref());
    }
    let role = args.client_role()?;
    let api = Api::new(&args.data_dir, args.server, role)?;
    let run: Run = match args.action {
        Action::Deploy { operation } => {
            if !matches!(
                operation,
                deploy::Operation::Status { .. } | deploy::Operation::History(_)
            ) {
                ensure!(
                    matches!(args.role, Some(Role::Publisher | Role::Admin)),
                    "specify --role publisher or admin"
                );
            }
            return Box::pin(deploy::execute(&api, &args.data_dir, operation)).await;
        }
        Action::Steam { operation } => {
            ensure!(
                matches!(args.role, Some(Role::Publisher | Role::Admin)),
                "specify --role publisher or admin"
            );
            return Box::pin(steam::execute(&api, &args.data_dir, operation)).await;
        }
        Action::Channels { project, page } => {
            return page.show(&api, "channels", Some(project), args.json).await;
        }
        Action::Fetch { assignment, out } => {
            let (sha256, size) = api.fetch(assignment, &out).await?;
            println!(
                "{}",
                serde_json::json!({"assignment":assignment.to_string(),"sha256":sha256,"size":size,"out":out})
            );
            return Ok(());
        }
        Action::Mcp => return mcp::serve(&api, role).await,
        Action::Projects => return print_data(api.get("projects"), args.json).await,
        Action::ExtensionOverview => return print_data(api.get("extensions"), args.json).await,
        Action::Queue => return print_data(api.get("queue"), args.json).await,
        Action::Agent { id, mode } => {
            let request = match mode {
                AgentMode::Status => api.get(&format!("agents/{id}")),
                AgentMode::Drain => api.post(&format!("agents/{id}/drain")),
                AgentMode::Resume => api.post(&format!("agents/{id}/resume")),
            };
            return print_data(request, args.json).await;
        }
        Action::Start {
            project,
            confirm_publish,
        } => {
            let pipeline: Pipeline = response(api.start(&project, confirm_publish)).await?;
            return display_pipeline(&pipeline, args.json);
        }
        Action::Diagnostics { id } => {
            return print_data(api.report(id, "diagnostics"), args.json).await;
        }
        Action::Errors { id } => return print_data(api.report(id, "errors"), args.json).await,
        Action::Game { id } => return print_data(api.report(id, "game"), args.json).await,
        Action::Changes { id } => return print_data(api.report(id, "changes"), args.json).await,
        Action::Tests { id } => return print_data(api.report(id, "tests"), args.json).await,
        Action::Metrics { id } => return print_data(api.report(id, "metrics"), args.json).await,
        Action::Ask { id, question } => return print_data(api.ask(id, &question), args.json).await,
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
        Action::Cancel { id } => response(api.cancel(id)).await?,
        Action::Status { id } => api.status(id).await?,
        Action::Logs { id, follow, offset } => {
            return api.logs(id, offset, follow, args.json).await;
        }
        Action::Wait { .. } => unreachable!("wait has its own exit code"),
        Action::List(page) => return page.show(&api, "runs", None, args.json).await,
        Action::Details { id } => {
            let pipeline: Pipeline = response(api.get(&format!("pipelines/{id}"))).await?;
            if args.json {
                return display_pipeline(&pipeline, true);
            }
            println!("{}", serde_json::to_string_pretty(&pipeline.plan)?);
            return display_pipeline(&pipeline, false);
        }
        Action::Retry {
            id,
            confirm_publish,
        } => {
            let pipeline: Pipeline = response(api.retry(id, confirm_publish)).await?;
            return display_pipeline(&pipeline, args.json);
        }
        Action::Pipelines { page, project } => {
            return page.show(&api, "pipelines", project, args.json).await;
        }
        Action::Artifacts { id } => {
            return print_data(api.report(id, "artifacts"), args.json).await;
        }
        Action::Download { id, path, out } => {
            let (sha256, size) = api.download(id, &path, &out).await?;
            if args.json {
                println!(
                    "{}",
                    serde_json::json!({"run_id":id.to_string(),"path":path,"out":out,"sha256":sha256,"size":size})
                );
            } else {
                println!("{}  {} bytes  {}", sha256, size, out.display());
            }
            return Ok(());
        }
        Action::Extension { .. }
        | Action::IntegrationCheck { .. }
        | Action::Doctor(_)
        | Action::CheckProjects { .. }
        | Action::Init { .. }
        | Action::ArtifactStorage { .. }
        | Action::Backup { .. }
        | Action::Restore { .. }
        | Action::RotateTokens { .. }
        | Action::Serve { .. }
        | Action::Pipeline { .. }
        | Action::AcceleratorProject { .. }
        | Action::LodeInspect { .. } => {
            unreachable!()
        }
    };
    if args.json {
        println!("{}", serde_json::to_string(&run)?);
    } else {
        display_run(&run);
    }
    Ok(())
}

async fn print_data(request: RequestBuilder, json: bool) -> Result<()> {
    let value: serde_json::Value = response(request).await?;
    if json {
        println!("{value}");
    } else {
        println!("{}", serde_json::to_string_pretty(&value)?);
    }
    Ok(())
}

fn display_pipeline(pipeline: &Pipeline, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string(pipeline)?);
    } else {
        println!(
            "{}  {:?}  {}",
            pipeline.pipeline_id, pipeline.status, pipeline.plan.config_hash
        );
        for run in &pipeline.runs {
            print!("  {}  ", run.name.as_deref().unwrap_or("-"));
            display_run(run);
        }
    }
    Ok(())
}

fn display_run(run: &Run) {
    print!("{}  {:?}", run.run_id, run.status);
    if let Some(attempt) = &run.attempt_id {
        print!("  attempt={attempt}");
    }
    if let Some(code) = run.exit_code {
        print!("  exit={code}");
    }
    if let Some(reason) = &run.reason {
        print!("  {reason:?}");
    }
    if let Some(spec) = &run.accelerator {
        print!(
            "  accelerator={}/{} {:?}",
            spec.provider, spec.profile, spec.mode
        );
        if let Some(pin) = &spec.pin {
            print!("  v{} sha256={}", pin.version, pin.sha256);
        }
        if let Some(a) = &run.acceleration {
            if !a.started {
                print!("  not started");
            } else {
                let count = |n: Option<u64>| n.map_or_else(|| "?".to_owned(), |v| v.to_string());
                if a.fallback {
                    print!("  local fallback (provider unavailable)");
                }
                print!(
                    "  {}ms local={} remote={} retried={} cached={}",
                    a.duration_ms,
                    count(a.local),
                    count(a.remote),
                    count(a.retried),
                    count(a.cached)
                );
                if a.incomplete {
                    print!("  incomplete");
                }
            }
        } else if run.attempt_id.is_some() {
            print!("  actions unknown");
        }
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
    fn new(dir: &Path, server: Url, role: Role) -> Result<Self> {
        let token_file = role.credential();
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
        let bearer = fs::read_to_string(dir.join(token_file))
            .with_context(|| format!("Cannot read {token_file}"))?;
        let client = Client::builder()
            .https_only(true)
            .tls_built_in_root_certs(false)
            .add_root_certificate(Certificate::from_pem(&cert)?)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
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

    fn start(&self, project: &str, confirm_publish: bool) -> RequestBuilder {
        self.post(&format!("projects/{project}/start"))
            .query(&[("confirm_publish", confirm_publish)])
    }

    fn retry(&self, id: Uuid, confirm_publish: bool) -> RequestBuilder {
        self.post(&format!("pipelines/{id}/retry"))
            .query(&[("confirm_publish", confirm_publish)])
    }

    fn cancel(&self, id: Uuid) -> RequestBuilder {
        self.post(&format!("runs/{id}/cancel"))
    }

    fn ask(&self, id: Uuid, question: &str) -> RequestBuilder {
        self.post(&format!("runs/{id}/ask"))
            .timeout(Duration::from_secs(95))
            .json(&serde_json::json!({"question":question}))
    }

    fn report(&self, id: Uuid, section: &'static str) -> RequestBuilder {
        self.get(&format!("runs/{id}/{section}"))
    }

    async fn status(&self, id: Uuid) -> Result<Run> {
        response(self.get(&format!("runs/{id}"))).await
    }

    async fn download(&self, id: Uuid, path: &str, out: &Path) -> Result<(String, u64)> {
        self.transfer(
            self.get(&format!("runs/{id}/artifact"))
                .query(&[("path", path)]),
            out,
            None,
        )
        .await
    }

    async fn fetch(&self, id: Uuid, out: &Path) -> Result<(String, u64)> {
        let record: serde_json::Value = response(
            self.get(&format!("channels/{id}"))
                .timeout(Duration::from_secs(1800)),
        )
        .await?;
        let expected = record["sha256"]
            .as_str()
            .context("missing assignment hash")?;
        self.transfer(
            self.get(&format!("channels/{id}/download")),
            out,
            Some(expected),
        )
        .await
    }

    async fn transfer(
        &self,
        request: RequestBuilder,
        out: &Path,
        expected: Option<&str>,
    ) -> Result<(String, u64)> {
        use sha2::{Digest, Sha256};
        use tokio::io::AsyncWriteExt;

        ensure!(!out.try_exists()?, "destination already exists");
        let out = std::path::absolute(out)?;
        let parent = out.parent().context("missing output directory")?;
        let mut response = request
            .timeout(Duration::from_secs(7200))
            .send()
            .await?
            .error_for_status()?;
        let hash = response
            .headers()
            .get("x-smelter-sha256")
            .context("missing artifact digest")?
            .to_str()?
            .to_owned();
        let size = response.content_length().context("missing artifact size")?;
        ensure!(
            expected.is_none_or(|value| value == hash),
            "unexpected assignment digest"
        );
        let (file, stage) = tempfile::NamedTempFile::new_in(parent)?.into_parts();
        let mut file = tokio::fs::File::from_std(file);
        let mut digest = Sha256::new();
        let mut count = 0u64;
        while let Some(chunk) = response.chunk().await? {
            digest.update(&chunk);
            count += chunk.len() as u64;
            file.write_all(&chunk).await?;
        }
        ensure!(
            count == size && format!("{:x}", digest.finalize()) == hash,
            "artifact verification failed"
        );
        file.flush().await?;
        file.sync_all().await?;
        drop(file);
        stage.persist_noclobber(out)?;
        Ok((hash, size))
    }

    async fn logs(&self, id: Uuid, mut offset: u64, follow: bool, json: bool) -> Result<()> {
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
    fn mcp_defaults_to_reader_even_with_an_admin_token() -> Result<()> {
        let dir = tempfile::tempdir()?;
        save_token(&dir.path().join("admin.token"), "admin")?;
        let parse = |args: &[&str]| {
            Cli::try_parse_from(
                ["smelter", "--data-dir", dir.path().to_str().unwrap()]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
        };
        assert_eq!(parse(&["mcp"])?.client_role()?, Role::Reader);
        assert_eq!(
            parse(&["--role", "operator", "mcp"])?.client_role()?,
            Role::Operator
        );
        assert_eq!(
            parse(&["mcp", "--role", "publisher"])?.client_role()?,
            Role::Publisher
        );
        assert!(parse(&["--role", "admin", "mcp"])?.client_role().is_err());
        assert_eq!(
            parse(&["--role", "reader", "start", "demo"])?.client_role()?,
            Role::Reader
        );
        assert!(parse(&["start", "../tokens"]).is_err());
        assert!(parse(&["--role", "../admin", "start", "demo"]).is_err());
        Ok(())
    }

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
