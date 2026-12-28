//! Dedicated M10 worker transport. No ordinary token, admin route or legacy
//! registration is exposed. Only the trusted PSina host creates short grants.
use super::{Shared, artifacts, digest, psina, secret, session, store::now_ms};
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Extension, Router,
    extract::{Request, State, ws::WebSocketUpgrade},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use axum_server::tls_rustls::RustlsConfig;
use serde::Deserialize;
use serde_json::{Value, json};
use smelter_protocol::{Capabilities, Requirements};
use sqlx::SqliteConnection;
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::oneshot, time::Instant};
use uuid::Uuid;

const PROTOCOL: &str = "smelter.m10.v1";
const HEADER: &str = "x-smelter-worker";
fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .context("missing worker field")
}
fn id() -> String {
    Uuid::new_v4().to_string()
}
#[derive(Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Decision {
    grant_id: String,
    generation: u64,
    request_id: String,
    decision_id: String,
}
#[derive(Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Pair {
    job_id: String,
    claim: Decision,
    submit: Decision,
}
impl Pair {
    fn validate(&self) -> Result<()> {
        for d in [&self.claim, &self.submit] {
            for s in [&d.grant_id, &d.request_id, &d.decision_id, &self.job_id] {
                ensure!(Uuid::parse_str(s)?.to_string() == *s, "noncanonical id");
            }
            ensure!(d.generation > 0, "generation");
        }
        ensure!(
            self.claim.grant_id != self.submit.grant_id
                && self.claim.request_id != self.submit.request_id
                && self.claim.decision_id != self.submit.decision_id,
            "mixed decisions"
        );
        Ok(())
    }
}
#[derive(Clone, PartialEq, Eq)]
struct Offer {
    pipeline: String,
    run: String,
    lease: String,
}
struct Window {
    pair: Pair,
    wall: i64,
    until: Instant,
}
struct Challenge {
    id: String,
    payload: Option<String>,
    response: oneshot::Sender<Vec<u8>>,
}
#[derive(Default)]
struct StateData {
    revoked: bool,
    challenge: Option<Challenge>,
    transfer: Option<String>,
    offer: Option<Offer>,
    window: Option<Window>,
    attempt: Option<String>,
}
#[derive(Clone)]
pub(super) struct Binding(Arc<Registration>);
type Reservations = Arc<Mutex<HashMap<String, String>>>;
struct Registration {
    reservations: Reservations,
    agent: String,
    executor: String,
    version: u64,
    installation: String,
    project_id: String,
    project: String,
    isolated: bool,
    capabilities: Requirements,
    state: Mutex<StateData>,
}
impl Binding {
    fn state(&self) -> std::sync::MutexGuard<'_, StateData> {
        self.0.state.lock().expect("worker state")
    }
    pub(super) fn revoke(&self) {
        let mut s = self.state();
        s.revoked = true;
        self.0.reservations.lock().unwrap().remove(self.agent());
        s.challenge = None;
    }
    fn request(&self, lease: &str, payload: &str) -> Result<oneshot::Receiver<Vec<u8>>> {
        self.ready()?;
        let mut s = self.state();
        ensure!(
            !s.revoked
                && s.offer.as_ref().is_some_and(|o| o.lease == lease)
                && s.challenge.is_none(),
            "unavailable"
        );
        let (response, rx) = oneshot::channel();
        s.challenge = Some(Challenge {
            id: id(),
            payload: Some(payload.to_owned()),
            response,
        });
        Ok(rx)
    }
    pub(super) fn challenge(&self) -> Option<String> {
        let mut s = self.state();
        let c = s.challenge.as_mut()?;
        Some(json!({"m10_sign":c.payload.take()?,"challenge":c.id}).to_string())
    }
    pub(super) fn signature(&self, v: &Value) -> Result<()> {
        self.ready()?;
        let c = self.state().challenge.take().context("unexpected proof")?;
        let bytes: Vec<u8> = serde_json::from_value(v["m10_signature"].clone())?;
        ensure!(
            bytes.len() == 64
                && v["challenge"] == c.id
                && c.payload.is_none()
                && c.response.send(bytes).is_ok(),
            "worker proof"
        );
        Ok(())
    }
    pub(super) fn ready(&self) -> Result<()> {
        let s = self.state();
        ensure!(!s.revoked, "worker revoked");
        if let Some(w) = &s.window {
            ensure!(
                w.until > Instant::now() && w.wall > now_ms(),
                "grant expired"
            )
        }
        Ok(())
    }
    pub(super) fn remaining(&self) -> Result<u64> {
        self.ready()?;
        let s = self.state();
        let w = s.window.as_ref().context("missing lease")?;
        let ms = w
            .until
            .saturating_duration_since(Instant::now())
            .as_millis() as u64;
        ensure!(ms > 0 && !s.revoked, "expired");
        Ok(ms)
    }
    pub(super) fn live(&self, attempt: &str) -> Result<(String, i64)> {
        self.ready()?;
        let s = self.state();
        ensure!(
            !s.revoked && s.attempt.as_deref() == Some(attempt),
            "unbound attempt"
        );
        let w = s.window.as_ref().context("missing lease")?;
        Ok((s.offer.as_ref().context("offer")?.lease.clone(), w.wall))
    }
    pub(super) fn transfer(&self, attempt: &str) -> Result<String> {
        self.live(attempt)?;
        let mut s = self.state();
        ensure!(s.transfer.is_none() && !s.revoked, "already assigned");
        let token = secret();
        s.transfer = Some(digest(&token));
        Ok(token)
    }
    pub(super) fn check_worker(&self, caps: &Capabilities) -> Result<()> {
        let local = &self.0.capabilities;
        ensure!(
            caps.m2
                && self.isolated() == caps.isolation
                && super::store::supports(caps, local)
                && caps.labels.iter().all(|l| local.labels.contains(l))
                && caps.tools == local.tools
                && caps.gpu == local.gpu,
            "unapproved worker capabilities"
        );
        Ok(())
    }
    pub(super) fn isolated(&self) -> bool {
        self.0.isolated
    }
    pub(super) async fn accepts(&self, tx: &mut SqliteConnection, pipeline: &str) -> Result<bool> {
        let r = &self.0;
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM m10_origins o JOIN pipelines p USING(pipeline_id)
         JOIN psina_jobs j USING(pipeline_id) WHERE p.pipeline_id=? AND p.project=?
         AND json_extract(o.origin,'$.installation')=? AND json_extract(o.origin,'$.project_id')=?
         AND json_extract(o.origin,'$.local_project')=p.project AND json_extract(o.origin,'$.request_id')=j.request_id
         AND json_extract(o.origin,'$.actor')=j.actor)")
         .bind(pipeline).bind(&r.project).bind(&r.installation).bind(&r.project_id).fetch_one(tx).await?)
    }
    pub(super) fn agent(&self) -> &str {
        &self.0.agent
    }
    pub(super) fn finished(&self) {
        let mut s = self.state();
        s.attempt = None;
        self.0.reservations.lock().unwrap().remove(self.agent());
        s.transfer = None;
        s.window = None;
        s.offer = None;
    }
    // Do not spend a second pair of grants while the first is being checked.
    // The scheduler runs under the same one-connection transaction as assignment.
    pub(super) fn reserved(&self, run: &str) -> bool {
        self.0
            .reservations
            .lock()
            .unwrap()
            .iter()
            .any(|(agent, id)| id == run && agent != self.agent())
    }
    pub(super) fn pending(&self, run: &str) -> bool {
        let s = self.state();
        s.offer.as_ref().is_some_and(|o| o.run == run) && s.window.is_none()
    }
    pub(super) fn offer(&self, pipeline: &str, run: &str) -> Result<bool> {
        self.ready()?;
        let mut s = self.state();
        ensure!(!s.revoked && s.attempt.is_none(), "worker busy");
        if s.offer
            .as_ref()
            .is_some_and(|o| o.run == run && o.pipeline == pipeline)
        {
            return Ok(s.window.is_some());
        }
        ensure!(s.window.is_none(), "queue changed after approval");
        self.0
            .reservations
            .lock()
            .unwrap()
            .insert(self.agent().to_owned(), run.to_owned());
        s.offer = Some(Offer {
            pipeline: pipeline.to_owned(),
            run: run.to_owned(),
            lease: id(),
        });
        Ok(false)
    }
    fn peek(&self) -> Result<Value> {
        self.ready()?;
        let s = self.state();
        Ok(match &s.offer {
            None => Value::Null,
            Some(o) => {
                json!({"pipeline_id":o.pipeline,"run_id":o.run,"lease_id":o.lease,"attempt_id":s.attempt})
            }
        })
    }
    fn allow(&self, q: &Value) -> Result<()> {
        self.ready()?;
        let mut s = self.state();
        let o = s.offer.as_ref().context("no offer")?;
        ensure!(
            !s.revoked
                && q["lease_id"] == o.lease
                && q["pipeline_id"] == o.pipeline
                && q["run_id"] == o.run
                && q["executor_id"] == self.0.executor
                && q["version"] == self.0.version,
            "worker mismatch"
        );
        let pair: Pair = serde_json::from_value(q["pair"].clone())?;
        pair.validate()?;
        let wall = q["deadline"].as_i64().context("no deadline")?;
        let ms = wall.saturating_sub(now_ms());
        ensure!(
            (1..=5000).contains(&ms)
                && s.window
                    .as_ref()
                    .is_none_or(|w| w.pair == pair && w.until > Instant::now()),
            "invalid renewal"
        );
        s.window = Some(Window {
            pair,
            wall,
            until: Instant::now() + Duration::from_millis(ms as u64),
        });
        Ok(())
    }
    pub(super) async fn record(
        &self,
        tx: &mut SqliteConnection,
        run: &str,
        attempt: &str,
    ) -> Result<()> {
        let (o, pair) = {
            self.ready()?;
            let s = self.state();
            let o = s.offer.as_ref().context("worker offer")?.clone();
            ensure!(
                o.run == run && !s.revoked && s.attempt.is_none(),
                "worker changed"
            );
            (o, s.window.as_ref().context("worker grant")?.pair.clone())
        };
        let r = &self.0;
        sqlx::query("INSERT INTO m10_worker_leases(lease_id,installation,project_id,local_project,executor_id,version,job_id,agent_id,pipeline_id,run_id,attempt_id,isolation) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)")
            .bind(o.lease).bind(&r.installation).bind(&r.project_id).bind(&r.project).bind(&r.executor).bind(r.version as i64)
            .bind(pair.job_id).bind(&r.agent).bind(o.pipeline).bind(run).bind(attempt).bind(r.isolated)
            .execute(&mut *tx).await?;
        for (op, d) in [("worker.claim", pair.claim), ("worker.submit", pair.submit)] {
            sqlx::query("INSERT INTO m10_worker_decisions(attempt_id,operation,grant_id,generation,request_id,decision_id,receipt_id) VALUES(?,?,?,?,?,?,?)")
                .bind(attempt).bind(op).bind(d.grant_id).bind(d.generation as i64).bind(d.request_id).bind(d.decision_id).bind(id()).execute(&mut *tx).await?;
        }
        self.ready()?;
        self.state().attempt = Some(attempt.to_owned());
        Ok(())
    }
}
type Registrations = Arc<Mutex<HashMap<String, Binding>>>;

struct Listener {
    reservations: Reservations,
    installation: String,
    registrations: Registrations,
    handle: axum_server::Handle<SocketAddr>,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
    app: Shared,
}
#[derive(Default)]
pub(super) struct Host(Option<Listener>);
impl Host {
    pub(super) async fn stop(&mut self) {
        if let Some(l) = self.0.take() {
            for b in l.registrations.lock().unwrap().values() {
                b.revoke();
            }
            l.app.changes.send_replace(());
            l.handle.shutdown();
            let _ = l.task.await;
            // Upgraded sockets live independently from the listener.
            let _ = tokio::time::timeout(Duration::from_secs(5), async {
                while !l.app.online.lock().await.is_empty() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await;
        }
    }
    pub(super) async fn call(&mut self, app: &Shared, dir: &Path, q: &Value) -> Result<Value> {
        let op = field(q, "op")?;
        if op == "worker-stop" {
            self.stop().await;
            return Ok(json!({"ok":true}));
        }
        let installation = field(q, "installation")?;
        psina::m10_ready(&app.store.pool, installation).await?;
        if op == "worker-listen" {
            ensure!(self.0.is_none() && q["capability"] == PROTOCOL, "listener");
            let tls =
                RustlsConfig::from_pem_file(dir.join("cert.pem"), dir.join("key.pem")).await?;
            let addr: SocketAddr = field(q, "listen")?.parse()?;
            let tcp = std::net::TcpListener::bind(addr)?;
            tcp.set_nonblocking(true)?;
            let address = tcp.local_addr()?;
            sqlx::raw_sql(include_str!("managed_worker.sql"))
                .execute(&app.store.pool)
                .await?;
            let registrations = Registrations::default();
            let router = Router::new()
                .nest(
                    "/api/v1",
                    Router::new()
                        .route("/agent", get(connect))
                        .merge(artifacts::worker_routes())
                        .route_layer(middleware::from_fn_with_state(
                            registrations.clone(),
                            authenticate,
                        )),
                )
                .with_state(app.clone());
            let handle = axum_server::Handle::new();
            let server = axum_server::from_tcp_rustls(tcp, tls)?.handle(handle.clone());
            let task = tokio::spawn(server.serve(router.into_make_service()));
            self.0 = Some(Listener {
                reservations: Reservations::default(),
                installation: installation.into(),
                registrations,
                handle,
                task,
                app: app.clone(),
            });
            return Ok(json!({"address":address.to_string()}));
        }
        let l = self.0.as_ref().context("no listener")?;
        ensure!(
            l.installation == installation && !l.task.is_finished(),
            "wrong installation"
        );
        let pool = &app.store.pool;
        if op == "worker-receipts" {
            let rows=sqlx::query_scalar::<_,String>("SELECT json_object('action','machine-result','request_id',d.request_id,'decision_id',d.decision_id,'receipt_id',d.receipt_id,'outcome','completed')
                FROM m10_worker_decisions d JOIN m10_worker_leases l USING(attempt_id) JOIN runs r USING(run_id)
                WHERE l.installation=? AND d.acked=0 AND r.status IN ('failed','cancelled','succeeded','lost')
                  AND (d.operation='worker.claim' OR r.status!='lost' OR EXISTS(SELECT 1 FROM artifacts a WHERE a.attempt_id=d.attempt_id) OR l.data_received=1)
                ORDER BY d.rowid LIMIT 32").bind(installation).fetch_all(pool).await?;
            return Ok(Value::Array(
                rows.into_iter()
                    .map(|r| serde_json::from_str(&r))
                    .collect::<Result<_, _>>()?,
            ));
        }
        if op == "worker-ack" {
            let rows=sqlx::query("UPDATE m10_worker_decisions SET acked=1 WHERE request_id=? AND decision_id=? AND receipt_id=? AND attempt_id IN (SELECT attempt_id FROM m10_worker_leases WHERE installation=?)")
                .bind(field(q,"request_id")?).bind(field(q,"decision_id")?).bind(field(q,"receipt_id")?).bind(installation).execute(pool).await?.rows_affected();
            ensure!(rows == 1, "receipt");
            return Ok(json!({"ok":true}));
        }
        if op == "worker-register" {
            let project = field(q, "local_project")?;
            ensure!(app.access.registered(project), "unknown project");
            let executor = field(q, "executor_id")?;
            let version = q["version"]
                .as_u64()
                .filter(|v| *v > 0 && *v <= i64::MAX as u64)
                .context("worker key")?;
            let isolation = field(q, "isolation")?;
            ensure!(matches!(isolation, "trusted" | "isolated"), "isolation");
            let project_id = field(q, "project_id")?;
            let capabilities: Requirements = serde_json::from_value(q["capabilities"].clone())?;
            let agent = id();
            let token = secret();
            // The disposable listener token cannot authenticate on standalone routes.
            sqlx::query("INSERT INTO agents(id,digest) VALUES (?,?)")
                .bind(&agent)
                .bind(format!("revoked:m10:{agent}"))
                .execute(pool)
                .await?;
            let b = Binding(Arc::new(Registration {
                reservations: l.reservations.clone(),
                agent: agent.clone(),
                executor: executor.into(),
                version,
                installation: installation.into(),
                project: project.into(),
                project_id: project_id.into(),
                isolated: isolation == "isolated",
                capabilities,
                state: Mutex::default(),
            }));
            let mut registry = l.registrations.lock().unwrap();
            ensure!(
                !registry.values().any(|other| other.0.executor == executor),
                "duplicate worker"
            );
            registry.insert(digest(&token), b);
            return Ok(json!({"agent_id":agent,"token":token}));
        }
        let agent = field(q, "agent_id")?;
        if op == "worker-sign" {
            let payload = q["payload"]
                .as_str()
                .filter(|s| s.len() <= 16384)
                .context("signature request")?;
            let reply = l
                .registrations
                .lock()
                .unwrap()
                .values()
                .find(|b| b.agent() == agent)
                .context("missing worker")?
                .request(field(q, "lease_id")?, payload)?;
            app.changes.send_replace(());
            let signature = tokio::time::timeout(Duration::from_secs(2), reply).await??;
            return Ok(json!({"signature":signature}));
        }
        let mut registry = l.registrations.lock().unwrap();
        let (key, b) = registry
            .iter()
            .find(|(_, b)| b.agent() == agent)
            .context("worker")?;
        match op {
            "worker-peek" => return b.peek(),
            "worker-allow" => b.allow(q)?,
            "worker-revoke" => {
                b.revoke();
                let key = key.clone();
                registry.remove(&key);
            }
            _ => bail!("worker operation"),
        }
        app.changes.send_replace(());
        Ok(json!({"ok":true}))
    }
}

async fn authenticate(
    State(reg): State<Registrations>,
    mut req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let token = super::bearer(req.headers()).map_err(|_| StatusCode::UNAUTHORIZED)?;
    // The short enrollment authenticates only the WebSocket. A separate
    // transfer credential is sent on the approved socket for each attempt.
    let key = digest(token);
    let b = {
        let entries = reg.lock().unwrap();
        if req.uri().path().ends_with("/agent") {
            entries.get(&key)
        } else {
            entries
                .values()
                .find(|b| b.state().transfer.as_ref() == Some(&key))
        }
        .cloned()
        .ok_or(StatusCode::UNAUTHORIZED)?
    };
    b.ready().map_err(|_| StatusCode::FORBIDDEN)?;
    req.extensions_mut().insert(b);
    Ok(next.run(req).await)
}
async fn connect(
    State(app): State<Shared>,
    Extension(b): Extension<Binding>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    if headers.get(HEADER).is_none_or(|h| h != PROTOCOL)
        || headers
            .get(smelter_protocol::PROTOCOL_HEADER)
            .is_none_or(|h| h != smelter_protocol::WIRE_VERSION)
    {
        return Err(StatusCode::CONFLICT);
    }
    let mut response = ws
        .max_message_size(smelter_protocol::MAX_AGENT_MESSAGE)
        .on_upgrade(move |socket| session::managed(socket, app, b))
        .into_response();
    response
        .headers_mut()
        .insert(HEADER, PROTOCOL.parse().unwrap());
    response.headers_mut().insert(
        smelter_protocol::PROTOCOL_HEADER,
        smelter_protocol::WIRE_VERSION.parse().unwrap(),
    );
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn binding(slots: &Reservations) -> Binding {
        Binding(Arc::new(Registration {
            reservations: slots.clone(),
            agent: id(),
            executor: id(),
            version: 1,
            installation: "ci-a".into(),
            project_id: "tide".into(),
            project: "Tide".into(),
            isolated: false,
            capabilities: Default::default(),
            state: Default::default(),
        }))
    }
    fn decision() -> Value {
        json!({"request_id":id(),"decision_id":id(),"grant_id":id(),"generation":1})
    }
    #[test]
    fn exclusive_worker_attempt_cannot_be_renewed_with_other_decisions() -> Result<()> {
        let slots = Reservations::default();
        let first = binding(&slots);
        let other = binding(&slots);
        let mut caps = Capabilities {
            m2: true,
            ..Default::default()
        };
        first.check_worker(&caps)?;
        caps.isolation = true;
        assert!(first.check_worker(&caps).is_err());
        caps.isolation = false;
        caps.labels.push("release".into());
        assert!(first.check_worker(&caps).is_err());
        assert!(!first.offer("pipeline", "run")?);
        assert!(other.reserved("run"));
        assert!(!other.reserved("parallel"));
        let mut request = first.peek()?;
        request["executor_id"] = json!(first.0.executor);
        request["version"] = json!(1);
        request["deadline"] = json!(now_ms() + 4000);
        request["pair"] = json!({"job_id":id(),"claim":decision(),"submit":decision()});
        first.allow(&request)?;
        assert!(first.offer("pipeline", "run")?);
        let mut changed = request.clone();
        changed["pair"]["claim"] = decision();
        assert!(first.allow(&changed).is_err());
        let mut changed = request.clone();
        changed["lease_id"] = json!(id());
        assert!(first.allow(&changed).is_err());
        first.state().attempt = Some("current".to_owned());
        assert!(first.live("old").is_err());
        let token = first.transfer("current")?;
        assert!(!token.is_empty());
        assert!(first.transfer("current").is_err());
        first.state().window.as_mut().unwrap().until = Instant::now();
        assert!(first.allow(&request).is_err());
        assert!(first.live("current").is_err());
        first.revoke();
        assert!(!other.reserved("run"));
        assert!(first.peek().is_err());
        Ok(())
    }
}
