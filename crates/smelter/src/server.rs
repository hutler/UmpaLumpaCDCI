mod ai;
mod artifacts;
mod channels;
mod checks;
mod deployments;
mod diagnostics;
pub(crate) mod doctor;
mod events;
mod extension_report;
mod game;
mod log_tail;
#[cfg(feature = "log-timing")]
mod log_timing;
mod maintenance;
mod managed_worker;
pub(crate) mod operations;
pub(crate) mod projects;
pub(crate) mod psina;
mod session;
mod store;

use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, SeekFrom, Write},
    net::SocketAddr,
    path::Path,
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{Path as Id, Query, Request, State, ws::WebSocketUpgrade},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use axum_server::tls_rustls::RustlsConfig;
use serde::Deserialize;
use smelter_protocol::{LogChunk, Pipeline, Plan, Register, Registered, Run, StartRun, Token};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt},
    sync::watch,
};

use projects::{Access, FORBIDDEN, Role};
use store::{Store, digest, secret};

const ROLE_TOKENS: [&str; 4] = [
    "admin.token",
    "reader.token",
    "operator.token",
    "publisher.token",
];

fn model_token_digest(dir: &Path) -> Result<Option<String>> {
    let path = dir.join("ai.token");
    if !path.try_exists()? {
        return Ok(None);
    }
    Ok(Some(digest(fs::read_to_string(path)?.trim())))
}

pub fn init(dir: &Path, host: &str) -> Result<()> {
    let mut names = vec!["localhost".to_owned(), "127.0.0.1".into(), "::1".into()];
    if !names.iter().any(|name| name == host) {
        names.push(host.to_owned());
    }
    let identity = rcgen::generate_simple_self_signed(names)?;
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(dir)?;
    let _lock = lock_data(dir)?;
    let files = [
        ("admin.token", secret()),
        ("reader.token", secret()),
        ("operator.token", secret()),
        ("publisher.token", secret()),
        ("key.pem", identity.signing_key.serialize_pem()),
        ("cert.pem", identity.cert.pem()),
    ];
    for (name, _) in &files {
        ensure!(
            !dir.join(name).try_exists()?,
            "{name} already exists in {}",
            dir.display()
        );
    }
    for (name, text) in files {
        write_private(&dir.join(name), &text)?;
    }
    Ok(())
}

fn write_private(path: &Path, text: &str) -> Result<()> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(text.as_bytes())?;
    Ok(())
}

type Shared = Arc<App>;

struct App {
    store: Store,
    admin: String,
    reader: String,
    model: ai::Model,
    access: Access,
    online: tokio::sync::Mutex<std::collections::HashSet<String>>,
    changes: watch::Sender<()>,
}

fn lock_data(dir: &Path) -> Result<fs::File> {
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(dir.join("server.lock"))?;
    lock.try_lock()
        .context("server data directory already in use")?;
    Ok(lock)
}

pub async fn serve(dir: &Path, addr: SocketAddr, block_accelerator_migration: bool) -> Result<()> {
    // Take the maintenance lock before reading any potentially rotated credentials.
    let _lock = lock_data(dir)?;
    operations::rotation_complete(dir)?;
    let linked = smelter_db::check_directory(dir, false).await?;
    if linked {
        ensure!(
            addr.ip().is_loopback(),
            "linked standalone requires loopback"
        );
    }
    let token = fs::read_to_string(dir.join("admin.token")).context("run smelter init first")?;
    ensure!(token.trim().len() >= 32, "invalid administrator token");
    let tls = RustlsConfig::from_pem_file(dir.join("cert.pem"), dir.join("key.pem")).await?;
    // Reserve the port before migrations or background publishers can run.
    let listener = std::net::TcpListener::bind(addr)
        .with_context(|| format!("cannot bind HTTPS listener on {addr}"))?;
    let bound = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let server = axum_server::from_tcp_rustls(listener, tls)?;
    // An M0 data directory predates the read-only credential.
    let reader = dir.join("reader.token");
    if !reader.try_exists()? {
        write_private(&reader, &secret())?;
    }
    let reader = fs::read_to_string(reader)?;
    ensure!(
        reader.trim().len() >= 32 && reader.trim() != token.trim(),
        "invalid read-only token"
    );
    let access = Access::load(dir, token.trim(), reader.trim())?;
    let mut store = Store::open(dir).await?;
    // A confirmed M10 return authorizes the reviewed local queue only.
    // Never implicitly resume an old delivery, webhook or check outbox.
    let restricted = if linked {
        smelter_db::catalogue(&mut *store.pool.acquire().await?)
            .await?
            .m10()
    } else {
        false
    };
    store.block_accelerator_migration = block_accelerator_migration;
    let app = Arc::new(App {
        model: ai::Model::load(dir, store.pool.clone()).await,
        access,
        store,
        admin: digest(token.trim()),
        reader: digest(reader.trim()),
        online: Default::default(),
        changes: watch::channel(()).0,
    });
    let admin = Router::new()
        .merge(maintenance::routes())
        .route("/tokens", post(issue))
        .route("/runs", post(start))
        .route("/pipelines", post(submit))
        .route_layer(middleware::from_fn_with_state(app.clone(), require_admin));
    let mut protected = Router::new();
    if !restricted {
        protected = protected.merge(deployments::routes(dir, &app.store).await?);
    }
    let protected = protected
        .merge(channels::routes())
        .merge(projects::routes())
        .route("/queue", get(queue_snapshot))
        .route("/runs", get(list))
        .route("/runs/{id}", get(status))
        .route("/runs/{id}/game", get(game::get))
        .route("/runs/{id}/extension-report", get(extension_report::get))
        .route("/runs/{id}/cancel", post(cancel))
        .route("/runs/{id}/log", get(log))
        .route("/pipelines", get(pipelines))
        .route("/pipelines/{id}", get(details))
        .route("/pipelines/{id}/retry", post(retry))
        .route_layer(middleware::from_fn_with_state(app.clone(), authorize));
    let mut api = admin.merge(protected);
    if !restricted {
        checks::spawn(app.store.pool.clone(), dir).await?;
        api = api.merge(events::start(app.clone(), dir).await?);
    }
    let api = api
        .merge(artifacts::routes())
        .route("/register", post(register))
        .route("/agent", get(connect));
    let router = Router::new()
        .nest("/api/v1", api)
        .route("/", get(page))
        .route("/runs/{id}", get(page))
        .route("/app.js", get(js))
        .route("/app.css", get(css))
        .route("/favicon.ico", get(|| async { StatusCode::NO_CONTENT }))
        .layer(middleware::from_fn(headers))
        .with_state(app);
    eprintln!("Smelter listening on https://{bound}");
    server.serve(router.into_make_service()).await?;
    Ok(())
}

async fn headers(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        "default-src 'self'; img-src 'self' blob:; frame-ancestors 'none'; base-uri 'none'; object-src 'none'"
            .parse()
            .unwrap(),
    );
    response
}

async fn page() -> impl IntoResponse {
    axum::response::Html(include_str!("../../../web/dist/index.html"))
}

async fn js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../../../web/dist/app.js"),
    )
}

async fn css() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("../../../web/dist/app.css"),
    )
}

#[derive(Debug)]
struct Error(StatusCode, &'static str);

fn migration_error(err: &anyhow::Error) -> Option<Error> {
    let denied = err.downcast_ref::<store::MigrationDenied>()?;
    let status = match denied {
        store::MigrationDenied::Blocked => StatusCode::CONFLICT,
        store::MigrationDenied::Confirm => StatusCode::PRECONDITION_FAILED,
    };
    Some(Error(status, denied.message()))
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, self.1).into_response()
    }
}

impl From<anyhow::Error> for Error {
    fn from(error: anyhow::Error) -> Self {
        eprintln!("server error: {error:#}");
        Self(StatusCode::INTERNAL_SERVER_ERROR, "server error")
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::from(anyhow::Error::from(error))
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::from(anyhow::Error::from(error))
    }
}

const UNAUTHORIZED: Error = Error(StatusCode::UNAUTHORIZED, "invalid credentials");
const MISSING: Error = Error(StatusCode::NOT_FOUND, "run not found");
const BAD_OFFSET: Error = Error(StatusCode::BAD_REQUEST, "invalid log offset");

fn bearer(headers: &HeaderMap) -> Result<&str, Error> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(UNAUTHORIZED)
}

async fn require_admin(
    State(app): State<Shared>,
    req: Request,
    next: Next,
) -> Result<Response, Error> {
    match role(&app, req.headers())? {
        Role::Admin => Ok(next.run(req).await),
        _ => Err(FORBIDDEN),
    }
}

fn role(app: &App, headers: &HeaderMap) -> Result<Role, Error> {
    let key = digest(bearer(headers)?);
    if key == app.admin {
        Ok(Role::Admin)
    } else if key == app.reader {
        Ok(Role::Reader)
    } else {
        app.access.role(&key).ok_or(UNAUTHORIZED)
    }
}

async fn authorize(
    State(app): State<Shared>,
    mut req: Request,
    next: Next,
) -> Result<Response, Error> {
    let role = role(&app, req.headers())?;
    if role == Role::Reader
        && !matches!(
            *req.method(),
            axum::http::Method::GET | axum::http::Method::HEAD
        )
    {
        return Err(FORBIDDEN);
    }
    req.extensions_mut().insert(role);
    Ok(next.run(req).await)
}

fn can_read(app: &App, headers: &HeaderMap) -> bool {
    role(app, headers).is_ok()
}

#[derive(Deserialize)]
struct PipelineHistory {
    limit: Option<u32>,
    before: Option<String>,
    project: Option<String>,
}

fn check_limit(limit: Option<u32>) -> Result<(), Error> {
    if limit.is_some_and(|n| !(1..=1000).contains(&n)) {
        return Err(Error(StatusCode::BAD_REQUEST, "expected limit 1..1000"));
    }
    Ok(())
}

async fn pipelines(
    State(app): State<Shared>,
    Query(q): Query<PipelineHistory>,
) -> Result<Response, Error> {
    check_limit(q.limit)?;
    let body = app
        .store
        .export_pipelines(q.limit, q.before, q.project)
        .await?;
    Ok(([(header::CONTENT_TYPE, "application/json")], body).into_response())
}

async fn queue_snapshot(State(app): State<Shared>) -> Result<Json<serde_json::Value>, Error> {
    let online = app.online.lock().await.clone();
    Ok(Json(app.store.queue_snapshot(&online).await?))
}

async fn details(State(app): State<Shared>, Id(id): Id<String>) -> Result<Json<Pipeline>, Error> {
    Ok(Json(app.store.pipeline(&id).await?.ok_or(MISSING)?))
}

async fn submit(
    State(app): State<Shared>,
    Json(plan): Json<Plan>,
) -> Result<Json<Pipeline>, Error> {
    if plan.has_extensions() {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "extensions require a registered project",
        ));
    }
    if plan
        .engine
        .as_ref()
        .is_some_and(|e| !e.run_id.is_empty() || !e.sha256.is_empty())
    {
        return Err(Error(
            StatusCode::BAD_REQUEST,
            "engine pin is server-managed",
        ));
    }
    queue(app, plan).await
}

async fn queue(app: Shared, plan: Plan) -> Result<Json<Pipeline>, Error> {
    crate::config::validate(&plan)
        .map_err(|_| Error(StatusCode::BAD_REQUEST, "invalid pipeline snapshot"))?;
    let pipeline = app.store.submit(plan).await.map_err(|err| {
        if let Some(error) = migration_error(&err) {
            error
        } else if err.to_string() == "no matching successful engine build" {
            Error(StatusCode::CONFLICT, "no matching successful engine build")
        } else {
            Error::from(err)
        }
    })?;
    app.changes.send_replace(());
    Ok(Json(pipeline))
}

#[derive(Deserialize)]
struct RetryOptions {
    // Omitted by 1.3.0 clients and unattended automation.
    confirm_migration: Option<bool>,
    #[serde(default)]
    confirm_publish: bool,
}

async fn retry(
    State(app): State<Shared>,
    axum::Extension(role): axum::Extension<Role>,
    Id(id): Id<String>,
    Query(opts): Query<RetryOptions>,
) -> Result<Json<Pipeline>, Error> {
    let saved = app.store.pipeline(&id).await?.ok_or(MISSING)?;
    let access = projects::permission(&app, role, &id).await?;
    if !saved.status.is_terminal() {
        return Err(Error(StatusCode::CONFLICT, "pipeline is still active"));
    }
    if !opts.confirm_publish
        && (access.publishing || saved.plan.jobs.values().any(|job| job.publish))
    {
        return Err(Error(
            StatusCode::CONFLICT,
            "verify external publication status before retrying with --confirm-publish",
        ));
    }
    projects::schedule(
        &app,
        role,
        saved.plan,
        access,
        opts.confirm_migration.unwrap_or(true),
    )
    .await
}

async fn issue(State(app): State<Shared>) -> Result<Json<Token>, Error> {
    Ok(Json(app.store.issue().await?))
}

async fn register(
    State(app): State<Shared>,
    Json(enroll): Json<Register>,
) -> Result<Json<Registered>, Error> {
    Ok(Json(
        app.store
            .register(&enroll.token)
            .await?
            .ok_or(UNAUTHORIZED)?,
    ))
}

async fn connect(
    State(app): State<Shared>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, Error> {
    let agent = app
        .store
        .agent(bearer(&headers)?)
        .await?
        .ok_or(UNAUTHORIZED)?;
    use smelter_protocol::{PROTOCOL_HEADER, WIRE_VERSION, compatible};
    if !compatible(
        headers
            .get_all(PROTOCOL_HEADER)
            .iter()
            .map(|h| h.as_bytes()),
    ) {
        return Err(Error(StatusCode::CONFLICT, "incompatible agent protocol"));
    }
    let mut response = ws
        .max_message_size(smelter_protocol::MAX_AGENT_MESSAGE)
        .on_upgrade(move |socket| session::handle(socket, app, agent));
    response.headers_mut().insert(
        PROTOCOL_HEADER,
        header::HeaderValue::from_static(WIRE_VERSION),
    );
    Ok(response)
}

#[derive(Deserialize)]
struct History {
    limit: Option<u32>,
    before: Option<String>,
    #[serde(default)]
    include_active: bool,
}

async fn list(State(app): State<Shared>, Query(q): Query<History>) -> Result<Response, Error> {
    check_limit(q.limit)?;
    let Some(limit) = q.limit else {
        let body = app.store.export(q.before).await?;
        return Ok(([(header::CONTENT_TYPE, "application/json")], body).into_response());
    };
    Ok(Json(app.store.list(limit, q.before, q.include_active).await?).into_response())
}

async fn start(State(app): State<Shared>, Json(input): Json<StartRun>) -> Result<Json<Run>, Error> {
    if input.command.first().is_none_or(|s| s.trim().is_empty())
        || input.command.iter().any(|s| s.contains('\0'))
    {
        return Err(Error(StatusCode::BAD_REQUEST, "expected a valid command"));
    }
    let run = app.store.enqueue(&input.command).await?;
    app.changes.send_replace(());
    Ok(Json(run))
}

async fn status(State(app): State<Shared>, Id(id): Id<String>) -> Result<Json<Run>, Error> {
    Ok(Json(app.store.get(&id).await?.ok_or(MISSING)?))
}

async fn cancel(
    State(app): State<Shared>,
    axum::Extension(role): axum::Extension<Role>,
    Id(id): Id<String>,
) -> Result<Json<Run>, Error> {
    if role != Role::Admin {
        let run = app.store.get(&id).await?.ok_or(MISSING)?;
        projects::permission(&app, role, run.pipeline_id.as_deref().ok_or(FORBIDDEN)?).await?;
    }
    let run = app.store.cancel(&id).await?.ok_or(MISSING)?;
    app.changes.send_replace(());
    Ok(Json(run))
}

#[derive(Deserialize)]
struct Cursor {
    #[serde(default)]
    offset: u64,
}

async fn log(
    State(app): State<Shared>,
    Id(id): Id<String>,
    Query(cursor): Query<Cursor>,
) -> Result<Response, Error> {
    #[cfg(feature = "log-timing")]
    let start = std::time::Instant::now();
    let path = app.store.lookup_log(&id).await?.ok_or(MISSING)?;
    #[cfg(feature = "log-timing")]
    let found = std::time::Instant::now();
    let tail = app.store.tails.read(&id, cursor.offset);
    #[cfg(feature = "log-timing")]
    let source = if tail.is_some() { "tail" } else { "file" };
    let chunk = match tail {
        Some(chunk) => chunk,
        None => read_log(path, cursor).await?,
    };
    #[cfg(feature = "log-timing")]
    let timing = app.store.log_timing.header(&id, chunk.next, start, found);
    let response = Json(chunk).into_response();
    #[cfg(feature = "log-timing")]
    let response = {
        let mut response = response;
        response.headers_mut().insert("x-smelter-log-us", timing);
        let mode = app.store.log_timing.mode;
        response.headers_mut().insert(
            "x-smelter-log-source",
            header::HeaderValue::from_static(source),
        );
        response
            .headers_mut()
            .insert("x-smelter-log-mode", header::HeaderValue::from_static(mode));
        response
    };
    Ok(response)
}

async fn read_log(path: std::path::PathBuf, cursor: Cursor) -> Result<LogChunk, Error> {
    let offset = cursor.offset;
    let mut file = match File::open(path).await {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound && offset == 0 => {
            return Ok(LogChunk {
                text: String::new(),
                next: 0,
                eof: true,
            });
        }
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(BAD_OFFSET),
        Err(e) => return Err(e.into()),
    };
    let len = file.metadata().await?.len();
    let remaining = len.checked_sub(offset).ok_or(BAD_OFFSET)?;
    file.seek(SeekFrom::Start(offset)).await?;
    let mut bytes = vec![0; remaining.min(256 * 1024) as usize];
    file.read_exact(&mut bytes).await?;
    // A read may split a multibyte character. Do not advance past its first
    // byte until the entire character can be delivered.
    if let Err(e) = str::from_utf8(&bytes) {
        if e.error_len().is_some() {
            return Err(BAD_OFFSET);
        }
        bytes.truncate(e.valid_up_to());
    }
    let next = offset + bytes.len() as u64;
    let text = String::from_utf8(bytes).map_err(|_| BAD_OFFSET)?;
    Ok(LogChunk {
        text,
        next,
        eof: next == len,
    })
}
