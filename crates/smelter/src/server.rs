mod artifacts;
mod checks;
mod events;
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

use store::{Store, digest, secret};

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
    let files = [
        ("admin.token", secret()),
        ("reader.token", secret()),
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
    online: tokio::sync::Mutex<std::collections::HashSet<String>>,
    changes: watch::Sender<()>,
}

pub async fn serve(dir: &Path, addr: SocketAddr) -> Result<()> {
    let token = fs::read_to_string(dir.join("admin.token")).context("run smelter init first")?;
    ensure!(token.trim().len() >= 32, "invalid administrator token");
    let tls = RustlsConfig::from_pem_file(dir.join("cert.pem"), dir.join("key.pem")).await?;
    // A second instance must never mark another server's active runs lost.
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(dir.join("server.lock"))?;
    lock.try_lock()
        .context("server data directory already in use")?;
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
    let app = Arc::new(App {
        store: Store::open(dir).await?,
        admin: digest(token.trim()),
        reader: digest(reader.trim()),
        online: Default::default(),
        changes: watch::channel(()).0,
    });
    let admin = Router::new()
        .route("/tokens", post(issue))
        .route("/runs", get(list).post(start))
        .route("/runs/{id}", get(status))
        .route("/runs/{id}/cancel", post(cancel))
        .route("/runs/{id}/log", get(log))
        .route("/pipelines", get(pipelines).post(submit))
        .route("/pipelines/{id}", get(details))
        .route("/pipelines/{id}/retry", post(retry))
        .route_layer(middleware::from_fn_with_state(app.clone(), require_admin));
    checks::spawn(app.store.pool.clone(), dir).await?;
    let api = admin
        .merge(events::start(app.clone(), dir).await?)
        .merge(artifacts::routes())
        .route("/register", post(register))
        .route("/agent", get(connect));
    let router = Router::new()
        .nest("/api/v1", api)
        .route("/", get(page))
        .route("/runs/{id}", get(page))
        .route("/app.js", get(js))
        .route("/app.css", get(css))
        .layer(middleware::from_fn(headers))
        .with_state(app);
    eprintln!("Smelter listening on https://{addr}");
    axum_server::bind_rustls(addr, tls)
        .serve(router.into_make_service())
        .await?;
    Ok(())
}

async fn headers(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; object-src 'none'"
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

struct Error(StatusCode, &'static str);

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
    let read = req.method() == axum::http::Method::GET || req.method() == axum::http::Method::HEAD;
    if !(read && can_read(&app, req.headers())) && digest(bearer(req.headers())?) != app.admin {
        return Err(UNAUTHORIZED);
    }
    Ok(next.run(req).await)
}

fn can_read(app: &App, headers: &HeaderMap) -> bool {
    bearer(headers).is_ok_and(|token| {
        let token = digest(token);
        token == app.reader || token == app.admin
    })
}

async fn pipelines(State(app): State<Shared>) -> Result<Json<Vec<Pipeline>>, Error> {
    Ok(Json(app.store.pipelines().await?))
}

async fn details(State(app): State<Shared>, Id(id): Id<String>) -> Result<Json<Pipeline>, Error> {
    Ok(Json(app.store.pipeline(&id).await?.ok_or(MISSING)?))
}

async fn submit(
    State(app): State<Shared>,
    Json(plan): Json<Plan>,
) -> Result<Json<Pipeline>, Error> {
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
        if err.to_string() == "no matching successful engine build" {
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
    #[serde(default)]
    confirm_publish: bool,
}

async fn retry(
    State(app): State<Shared>,
    Id(id): Id<String>,
    Query(opts): Query<RetryOptions>,
) -> Result<Json<Pipeline>, Error> {
    let saved = app.store.pipeline(&id).await?.ok_or(MISSING)?;
    if !saved.status.is_terminal() {
        return Err(Error(StatusCode::CONFLICT, "pipeline is still active"));
    }
    if !opts.confirm_publish && saved.plan.jobs.values().any(|job| job.publish) {
        return Err(Error(
            StatusCode::CONFLICT,
            "verify external publication status before retrying with --confirm-publish",
        ));
    }
    queue(app, saved.plan).await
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
    Ok(ws
        .max_message_size(1024 * 1024)
        .on_upgrade(move |socket| session::handle(socket, app, agent)))
}

async fn list(State(app): State<Shared>) -> Result<Json<Vec<Run>>, Error> {
    Ok(Json(app.store.list().await?))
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

async fn cancel(State(app): State<Shared>, Id(id): Id<String>) -> Result<Json<Run>, Error> {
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
) -> Result<Json<LogChunk>, Error> {
    let run = app.store.get(&id).await?.ok_or(MISSING)?;
    let path = app.store.log_path(&run.run_id);
    let offset = cursor.offset;
    let mut file = match File::open(path).await {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound && offset == 0 => {
            return Ok(Json(LogChunk {
                text: String::new(),
                next: 0,
                eof: true,
            }));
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
    Ok(Json(LogChunk {
        text,
        next,
        eof: next == len,
    }))
}
