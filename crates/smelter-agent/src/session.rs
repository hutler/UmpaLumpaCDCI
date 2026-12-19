use crate::{credentials::Agent, workspace::Worker};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use smelter_protocol::{
    AgentMessage, Assignment, PROTOCOL_HEADER, ServerMessage, WIRE_VERSION, compatible,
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
    eprintln!("Agent {} connected", agent.credentials.agent_id);
    serve(ws, worker, retry).await
}

/// Session owns the attempt; losing the connection immediately drops its tree.
/// The bounded log channel applies backpressure to the command without blocking
/// incoming cancellations and heartbeat processing.
struct Attempt {
    id: String,
    seq: u64,
    cancel: Option<oneshot::Sender<()>>,
    log: mpsc::Receiver<String>,
    task: JoinHandle<Result<Option<i32>>>,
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
            let run = worker.run(&run_id, &attempt, &argv, job.as_deref(), tx);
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
        let (exit_code, reason) = match (&mut self.task).await? {
            _ if self.cancel.is_none() => (None, Some("cancelled".to_owned())),
            Ok(Some(code)) => (Some(code), None),
            Ok(None) => (None, Some("terminated by signal".to_owned())),
            Err(error) => (None, Some(format!("command failed: {error:#}"))),
        };
        Ok(AgentMessage::Finished {
            attempt_id,
            exit_code,
            reason,
        })
    }
}

async fn serve<S>(
    mut ws: WebSocketStream<S>,
    worker: &Worker,
    retry: &mut crate::reconnect::Backoff,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut beat = interval(Duration::from_secs(2));
    beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut lease = LEASE;
    let mut deadline = Instant::now() + lease;
    let mut active: Option<Attempt> = None;
    let mut announce = true;
    loop {
        if announce {
            let hello = AgentMessage::Hello {
                capabilities: worker.capabilities(),
            };
            timeout_at(
                deadline,
                ws.send(Message::Text(serde_json::to_string(&hello)?.into())),
            )
            .await??;
            announce = false;
        }
        let reply = tokio::select! {
            _ = sleep_until(deadline) => bail!("lease expired"),
            _ = beat.tick() => AgentMessage::Heartbeat,
            frame = ws.next() => {
                let text = match frame.context("server disconnected")?? {
                    Message::Text(text) => text,
                    Message::Close(_) => bail!("session closed"),
                    Message::Ping(_) | Message::Pong(_) => continue,
                    _ => bail!("unexpected WebSocket message"),
                };
                let message = serde_json::from_str(&text)?;
                retry.reset();
                match message {
                    ServerMessage::Heartbeat => deadline = Instant::now() + lease,
                    ServerMessage::Assign {run_id, attempt_id, command, lease_secs, job, ..} => {
                        ensure!(active.is_none(), "multiple concurrent assignments");
                        ensure!((1..=3600).contains(&lease_secs), "invalid lease duration");
                        lease = Duration::from_secs(lease_secs);
                        deadline = Instant::now() + lease;
                        active = Some(Attempt::start(worker, run_id, attempt_id, command, job)?);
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
                    announce = true;
                    lease = LEASE;
                    deadline = Instant::now() + lease;
                }
                message
            }
        };
        let text = serde_json::to_string(&reply)?;
        timeout_at(deadline, ws.send(Message::Text(text.into()))).await??;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::tests::fixture;
    use std::fs::File;
    use tokio_tungstenite::tungstenite::protocol::Role;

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
            tokio::spawn(async move { serve(client, &work, &mut Default::default()).await });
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
