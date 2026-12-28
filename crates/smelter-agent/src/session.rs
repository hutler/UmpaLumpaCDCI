use crate::{credentials::Agent, workspace::Worker};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use smelter_protocol::{
    ACCELERATOR_WIRE, Acceleration, AgentMessage, Assignment, Capabilities, ExtensionRegistry,
    ExtensionStatus, MAX_AGENT_MESSAGE, PROTOCOL_HEADER, ServerMessage, WIRE_VERSION, compatible,
    extensions,
};
use std::time::Duration;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{Instant, MissedTickBehavior, interval, sleep_until, timeout, timeout_at},
};
use tokio_tungstenite::{
    Connector, WebSocketStream, connect_async_tls_with_config,
    tungstenite::{Message, client::IntoClientRequest, http::HeaderValue},
};

const LEASE: Duration = Duration::from_secs(15);

pub async fn connect(
    agent: &Agent,
    worker: &Worker,
    retry: &mut crate::reconnect::Backoff,
) -> Result<()> {
    let mut request = agent.endpoint.as_str().into_client_request()?;
    let mut auth = HeaderValue::from_str(&format!("Bearer {}", agent.credentials.token))?;
    auth.set_sensitive(true);
    request.headers_mut().insert("authorization", auth);
    request
        .headers_mut()
        .insert(PROTOCOL_HEADER, HeaderValue::from_static(WIRE_VERSION));
    if agent.managed.is_some() {
        request.headers_mut().insert(
            "x-smelter-worker",
            HeaderValue::from_static("smelter.m10.v1"),
        );
    }
    let connector = Connector::Rustls(agent.tls.clone());
    let (ws, response) = timeout(
        LEASE,
        connect_async_tls_with_config(request, None, true, Some(connector)),
    )
    .await??;
    ensure!(
        compatible(
            response
                .headers()
                .get_all(PROTOCOL_HEADER)
                .iter()
                .map(|h| h.as_bytes())
        ),
        "incompatible server protocol"
    );
    ensure!(
        agent.managed.is_none()
            || response
                .headers()
                .get("x-smelter-worker")
                .is_some_and(|v| v == "smelter.m10.v1"),
        "managed listener required"
    );
    eprintln!("Agent {} connected", agent.credentials.agent_id);
    serve(ws, worker, retry, agent.managed.as_ref()).await
}

/// Session owns the attempt; losing the connection immediately drops its tree.
/// The bounded log channel applies backpressure to the command without blocking
/// incoming cancellations and heartbeat processing.
struct Attempt {
    id: String,
    seq: u64,
    cancel: Option<oneshot::Sender<()>>,
    log: mpsc::Receiver<String>,
    task: JoinHandle<(Result<Option<i32>>, Option<Acceleration>)>,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Attempt {
    fn start(
        worker: &Worker,
        run_id: String,
        id: String,
        argv: Vec<String>,
        job: Option<Box<Assignment>>,
    ) -> Result<Self> {
        ensure!(
            !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
            "invalid attempt id"
        );
        let worker = worker.clone();
        let attempt = id.clone();
        let (cancel, stop) = oneshot::channel();
        let (tx, log) = mpsc::channel(32);
        let task = tokio::spawn(async move {
            let timeout_secs = job.as_ref().map(|j| j.timeout_secs);
            let mut acceleration =
                job.as_ref()
                    .and_then(|j| j.accelerator.as_ref())
                    .map(|_| Acceleration {
                        incomplete: true,
                        ..Default::default()
                    });
            let result = {
                let run = worker.run(
                    &run_id,
                    &attempt,
                    &argv,
                    job.as_deref(),
                    tx,
                    acceleration.as_mut(),
                );
                let timed_run = async {
                    if let Some(seconds) = timeout_secs {
                        timeout(Duration::from_secs(seconds), run)
                            .await
                            .context("job timed out")?
                    } else {
                        run.await
                    }
                };
                tokio::select! {
                    _ = stop => Ok(None),
                    result = timed_run => result,
                }
            };
            (result, acceleration)
        });
        Ok(Self {
            id,
            seq: 0,
            cancel: Some(cancel),
            log,
            task,
        })
    }

    fn cancel(&mut self) {
        if let Some(tx) = self.cancel.take() {
            let _ = tx.send(());
        }
    }

    async fn output(&mut self) -> Result<AgentMessage> {
        let attempt_id = self.id.clone();
        if let Some(text) = self.log.recv().await {
            let seq = self.seq;
            self.seq += 1;
            return Ok(AgentMessage::Log {
                attempt_id,
                seq,
                text,
            });
        }
        // The channel closes after both streams have been drained.
        let (result, acceleration) = (&mut self.task).await?;
        let (exit_code, reason) = match result {
            _ if self.cancel.is_none() => (None, Some("cancelled".to_owned())),
            Ok(Some(code)) => (Some(code), None),
            Ok(None) => (None, Some("terminated by signal".to_owned())),
            Err(error) => (None, Some(format!("command failed: {error:#}"))),
        };
        Ok(AgentMessage::Finished {
            attempt_id,
            exit_code,
            reason,
            acceleration,
        })
    }
}

fn announcement(capabilities: Capabilities, held: bool) -> Result<(String, ExtensionRegistry)> {
    let mut message = if held {
        AgentMessage::Ready { capabilities }
    } else {
        AgentMessage::Hello { capabilities }
    };
    loop {
        let text = serde_json::to_string(&message)?;
        let (AgentMessage::Hello { capabilities } | AgentMessage::Ready { capabilities }) =
            &mut message
        else {
            unreachable!()
        };
        let registry = capabilities
            .extension_registry
            .as_mut()
            .context("missing extension status")?;
        if text.len() <= MAX_AGENT_MESSAGE {
            return Ok((text, registry.clone()));
        }
        if !capabilities.cache.is_empty() {
            // Only a scheduler preference. Prefer keeping all pinned versions.
            capabilities.cache.clear();
        } else if !capabilities.accelerators.is_empty() {
            capabilities.accelerators.clear();
            capabilities.accelerator_wire = None;
            eprintln!("agent message exceeds 1 MiB; all accelerator assignments suspended");
        } else if !capabilities.extensions.is_empty() {
            capabilities.extensions.clear();
            capabilities.extension_wire = None;
            registry.status = ExtensionStatus::TooLarge;
            eprintln!("agent message exceeds 1 MiB; all extension assignments suspended");
        } else {
            bail!("agent labels and tools exceed 1 MiB");
        }
    }
}

async fn serve<S>(
    mut ws: WebSocketStream<S>,
    worker: &Worker,
    retry: &mut crate::reconnect::Backoff,
    signer: Option<&crate::credentials::Signer>,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let managed = signer.is_some();
    let mut m10_lease: Option<String> = None;
    let mut beat = interval(Duration::from_millis(if managed { 500 } else { 2000 }));
    beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut lease = LEASE;
    let mut deadline = Instant::now() + lease;
    let mut active: Option<Attempt> = None;
    let mut previous: Option<ExtensionRegistry> = None;
    let mut last_disk = None;
    let mut next_disk_update = Instant::now();
    let mut next_probe = Instant::now();
    let mut advertised = false;
    let mut reservation = None;
    let mut poll = true;
    let mut confirm = false;
    loop {
        if poll || confirm {
            let worker = worker.clone();
            let last = previous.clone().filter(|_| !confirm);
            let check_due = Instant::now() >= next_probe;
            let data = worker
                .work
                .parent()
                .expect("absolute work directory")
                .to_owned();
            let disk_due = Instant::now() >= next_disk_update;
            let registry = data.join(crate::accelerator::REGISTRY);
            let (caps, guard, disk) = tokio::task::spawn_blocking(move || {
                let disk = crate::workspace::available_bytes(&worker.work).map(|n| n / 1_048_576);
                // A disk change must wake the scheduler even if all module pins are unchanged.
                // Idle legacy installations without profiles need no extra Hello.
                let probe = check_due && (advertised || registry.exists());
                let last = last
                    .as_ref()
                    .filter(|_| !probe && (!disk_due || disk == last_disk));
                let guard = if confirm {
                    worker
                        .work
                        .parent()
                        .and_then(|d| extensions::lock_registry(d).ok())
                } else {
                    None
                };
                (
                    worker.capabilities(last, confirm && guard.is_none(), disk),
                    guard,
                    disk,
                )
            })
            .await?;
            if check_due {
                next_probe = Instant::now() + Duration::from_secs(20);
            }
            if let Some(mut caps) = caps {
                if !caps.isolation {
                    caps.accelerator_wire = Some(ACCELERATOR_WIRE);
                    match crate::accelerator::available(data).await {
                        Ok(profiles) => caps.accelerators = profiles,
                        Err(error) => eprintln!("accelerator assignments suspended: {error}"),
                    }
                }
                advertised = !caps.accelerators.is_empty();
                last_disk = disk;
                // Bound unsolicited announcements on a busy volume. Ready and
                // the first Hello after Finished always carry a fresh sample.
                next_disk_update = Instant::now() + Duration::from_secs(4);
                let (text, registry) = announcement(caps, confirm)?;
                previous = Some(registry);
                // Keep the lock across selection, never across execution.
                if confirm {
                    reservation = Some(guard);
                }
                timeout_at(deadline, ws.send(Message::Text(text.into()))).await??;
            }
            poll = false;
            confirm = false;
        }
        let reply = tokio::select! {
            _ = sleep_until(deadline) => bail!("lease expired"),
            _ = beat.tick() => {
                poll = active.is_none() && reservation.is_none();
                AgentMessage::Heartbeat
            },
            frame = ws.next() => {
                let text = match frame.context("server disconnected")?? {
                    Message::Text(text) => text,
                    Message::Close(_) => bail!("session closed"),
                    Message::Ping(_) | Message::Pong(_) => continue,
                    _ => bail!("unexpected WebSocket message"),
                };
                if let Some(signer)=signer {
                    let frame:serde_json::Value=serde_json::from_str(&text)?;
                    if let Some(raw)=frame["m10_sign"].as_str() {
                        let response=serde_json::json!({"m10_signature":signer.proof(raw)?,"challenge":frame["challenge"]});
                        timeout_at(deadline,ws.send(Message::Text(response.to_string().into()))).await??;
                        continue;
                    }
                }
                let message:ServerMessage = serde_json::from_str(&text)?;
                if managed && (matches!(message,ServerMessage::Assign{..}) || (active.is_some() && matches!(message,ServerMessage::Heartbeat))) {
                    let frame:serde_json::Value=serde_json::from_str(&text)?;
                    let key=frame["m10_lease_id"].as_str().filter(|k|!k.is_empty()).context("no worker lease")?;
                    ensure!(m10_lease.as_ref().is_none_or(|old|old==key),"lease changed");
                    let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as u64;
                    let expiry=frame["m10_deadline_ms"].as_u64().context("no grant expiry")?;
                    ensure!(expiry>now && expiry-now<=5000 && Instant::now()<deadline,"expired worker decision");
                    let ttl=frame["m10_ttl_ms"].as_u64().filter(|v| (1..=5000).contains(v)).context("invalid worker TTL")?;
                    deadline=Instant::now()+Duration::from_millis(ttl.min(expiry-now));
                    m10_lease=Some(key.to_owned());
                }
                retry.reset();
                match message {
                    ServerMessage::Heartbeat => {
                        if reservation.is_none() && (!managed || active.is_none()) { deadline = Instant::now() + lease; }
                    }
                    ServerMessage::RefreshExtensions => {
                        ensure!(active.is_none() && reservation.is_none(), "unexpected registry refresh");
                        confirm = true;
                    }
                    ServerMessage::ReleaseExtensions => reservation = None,
                    ServerMessage::Assign {run_id, attempt_id, command, lease_secs, job, ..} => {
                        ensure!(active.is_none(), "multiple concurrent assignments");
                        ensure!((1..=3600).contains(&lease_secs), "invalid lease duration");
                        if job.as_ref().is_some_and(|job| job.accelerator.is_some()) {
                            ensure!(reservation.is_some(), "unnegotiated accelerator assignment");
                        }
                        reservation = None;
                        lease = Duration::from_secs(lease_secs);
                        if !managed { deadline = Instant::now() + lease; }
                        let assigned;
                        let executor=if managed {
                            let frame:serde_json::Value=serde_json::from_str(&text)?;
                            assigned=worker.assigned(frame["m10_transfer"].as_str().filter(|v|v.len()>=32).context("no transfer credential")?);
                            &assigned
                        } else {worker};
                        active = Some(Attempt::start(executor, run_id, attempt_id, command, job)?);
                    }
                    ServerMessage::Cancel {attempt_id} => {
                        if let Some(job) = active.as_mut().filter(|job| job.id == attempt_id) {
                            job.cancel();
                        }
                    }
                }
                continue;
            }
            message = async { active.as_mut().unwrap().output().await }, if active.is_some() => {
                let message = message?;
                if matches!(message, AgentMessage::Finished { .. }) {
                    active = None;
                    previous = None;
                    poll = true;
                    lease = LEASE;
                    deadline = Instant::now() + lease;
                }
                message
            }
        };
        let text = if managed
            && matches!(
                reply,
                AgentMessage::Finished { .. } | AgentMessage::Log { .. }
            ) {
            let mut frame = serde_json::to_value(&reply)?;
            frame["m10_lease_id"] = m10_lease.clone().context("missing worker lease")?.into();
            if active.is_none() {
                m10_lease = None;
            }
            serde_json::to_string(&frame)?
        } else {
            serde_json::to_string(&reply)?
        };
        timeout_at(deadline, ws.send(Message::Text(text.into()))).await??;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::tests::fixture;
    use std::fs::File;
    use tokio_tungstenite::tungstenite::protocol::Role;

    #[test]
    fn hello_and_refresh_bound_the_entire_encoded_message() -> Result<()> {
        let mut caps = Capabilities {
            labels: vec!["λ☕".into()],
            extension_registry: Some(ExtensionRegistry {
                revision: "a".repeat(64),
                status: ExtensionStatus::Ready,
                source_provider: true,
            }),
            extension_wire: Some(1),
            extensions: vec![extensions::Identity {
                id: "example.source".into(),
                version: "1.0.0".into(),
                kind: "source".into(),
                sha256: "b".repeat(64),
            }],
            ..Default::default()
        };
        let overhead = announcement(caps.clone(), false)?.0.len();
        caps.labels[0].push_str(&"X".repeat(MAX_AGENT_MESSAGE - overhead));
        for held in [false, true] {
            let (exact, state) = announcement(caps.clone(), held)?;
            assert_eq!(exact.len(), MAX_AGENT_MESSAGE);
            assert_eq!(state.status, ExtensionStatus::Ready);
            let mut cached = caps.clone();
            cached.cache.push("https://example.invalid".into());
            assert_eq!(announcement(cached, held)?.0, exact);
            let mut over = caps.clone();
            over.labels[0].push('X');
            let (text, state) = announcement(over.clone(), held)?;
            assert!(text.len() < MAX_AGENT_MESSAGE);
            assert_eq!(state.status, ExtensionStatus::TooLarge);
            let parsed: serde_json::Value = serde_json::from_str(&text)?;
            assert!(parsed["capabilities"].get("extensions").is_none());
            assert_eq!(parsed["capabilities"]["labels"][0], over.labels[0]);
            over.labels[0].push_str(&"Y".repeat(1024));
            assert!(announcement(over, held).is_err());
        }
        Ok(())
    }

    fn test_worker(work: &std::path::Path) -> Worker {
        use clap::Parser;
        let options = crate::Options::parse_from([
            "agent",
            "--ca",
            "dummy",
            "--data-dir",
            work.to_str().unwrap(),
        ]);
        Worker::new(
            &options,
            crate::credentials::Transfers {
                client: reqwest::Client::new(),
                server: String::new(),
                token: String::new(),
            }
            .into(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn attempt_rejects_path_traversal_and_workspace_reuse() {
        let dir = tempfile::tempdir().unwrap();
        let worker = test_worker(dir.path());
        assert!(Attempt::start(&worker, "run".into(), "../oops".into(), vec![], None).is_err());
        std::fs::create_dir(worker.work.join("used")).unwrap();
        let mut job = Attempt::start(
            &worker,
            "run".into(),
            "used".into(),
            fixture("nonzero"),
            None,
        )
        .unwrap();
        assert!(matches!(
            job.output().await.unwrap(),
            AgentMessage::Finished {
                exit_code: None,
                reason: Some(_),
                ..
            }
        ));
    }

    #[tokio::test]
    async fn accelerator_must_be_authorized_before_checkout() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let worker = test_worker(dir.path());
        let assign: Assignment = serde_json::from_value(serde_json::json!({
            "pipeline_id":"p","name":"job","timeout_secs":20,"inputs":[],"artifacts":[],
            "sources":[{"kind":"git","url":"https://example.invalid/repo","path":"src"}],
            "accelerator":{"provider":"uba","profile":"qa","mode":"prefer"}
        }))?;
        let command = [
            "ubt",
            "Probe",
            "Win64",
            "Development",
            "-Project=src/Probe.uproject",
        ]
        .map(String::from);
        let mut job = Attempt::start(
            &worker,
            "run".into(),
            "missing".into(),
            command.to_vec(),
            Some(Box::new(assign)),
        )?;
        let AgentMessage::Finished {
            exit_code,
            reason,
            acceleration,
            ..
        } = job.output().await?
        else {
            bail!("unexpected output before authorization")
        };
        assert!(exit_code.is_none() && reason.unwrap().contains("missing accelerator pin"));
        let summary = acceleration.unwrap();
        assert!(!summary.started && !summary.fallback && summary.incomplete);
        assert!(!worker.work.join("missing").exists());
        Ok(())
    }

    #[tokio::test]
    async fn dispatch_confirmation_holds_only_a_short_registry_read_lock() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let worker = test_worker(dir.path());
        let (server, client) = tokio::io::duplex(8192);
        let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
        let agent =
            tokio::spawn(
                async move { serve(client, &worker, &mut Default::default(), None).await },
            );
        timeout(Duration::from_secs(8), async {
            let frame = server.next().await.unwrap()?.into_data();
            assert!(matches!(
                serde_json::from_slice(&frame)?,
                AgentMessage::Hello { .. }
            ));
            let request = serde_json::to_string(&ServerMessage::RefreshExtensions)?;
            server.send(Message::Text(request.into())).await?;
            loop {
                let frame = server.next().await.unwrap()?.into_data();
                if matches!(serde_json::from_slice(&frame)?, AgentMessage::Ready { .. }) {
                    break;
                }
            }
            let file = File::options()
                .read(true)
                .write(true)
                .open(dir.path().join("extensions.lock"))?;
            assert!(matches!(
                file.try_lock(),
                Err(std::fs::TryLockError::WouldBlock)
            ));
            let release = serde_json::to_string(&ServerMessage::ReleaseExtensions)?;
            server.send(Message::Text(release.into())).await?;
            while file.try_lock().is_err() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            drop(server);
            assert!(agent.await?.is_err());
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        Ok(())
    }

    #[tokio::test]
    async fn lost_socket_stops_the_process_tree() {
        assert_stopped(true).await;
    }

    #[tokio::test]
    async fn lost_heartbeat_stops_the_process_tree() {
        assert_stopped(false).await;
    }

    async fn assert_stopped(disconnect: bool) {
        let dir = tempfile::tempdir().unwrap();
        let work = test_worker(dir.path());
        let (server, client) = tokio::io::duplex(8192);
        let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
        let agent =
            tokio::spawn(async move { serve(client, &work, &mut Default::default(), None).await });
        timeout(Duration::from_secs(8), async {
            let assign = ServerMessage::Assign {
                run_id: "r".into(),
                job_id: "j".into(),
                attempt_id: "a".into(),
                command: fixture("parent"),
                lease_secs: if disconnect { 15 } else { 2 },
                job: None,
            };
            server
                .send(Message::Text(
                    serde_json::to_string(&assign).unwrap().into(),
                ))
                .await
                .unwrap();
            let mut text = String::new();
            let mut next = 0;
            while !text.contains("child ready") {
                let frame = server.next().await.unwrap().unwrap();
                if let AgentMessage::Log {
                    text: part, seq, ..
                } = serde_json::from_slice(&frame.into_data()).unwrap()
                {
                    text.push_str(&part);
                    assert_eq!(seq, next);
                    next += 1;
                }
            }
            let lock = File::options()
                .read(true)
                .write(true)
                .open(dir.path().join("work/a/child.lock"))
                .unwrap();
            assert!(matches!(
                lock.try_lock(),
                Err(std::fs::TryLockError::WouldBlock)
            ));
            if disconnect {
                drop(server);
            }
            let error = agent.await.unwrap().unwrap_err();
            if !disconnect {
                assert_eq!(error.to_string(), "lease expired");
            }
            while lock.try_lock().is_err() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("lost session left a running process");
    }
}
