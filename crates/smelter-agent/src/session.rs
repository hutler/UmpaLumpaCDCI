use crate::{credentials::Agent, executor};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use smelter_protocol::{AgentMessage, ServerMessage};
use std::{io, path::Path, time::Duration};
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

pub async fn connect(agent: &Agent, work: &Path) -> Result<()> {
    let mut request = agent.endpoint.as_str().into_client_request()?;
    let mut auth = HeaderValue::from_str(&format!("Bearer {}", agent.credentials.token))?;
    auth.set_sensitive(true);
    request.headers_mut().insert("authorization", auth);
    let connector = Connector::Rustls(agent.tls.clone());
    let (ws, _) = timeout(
        LEASE,
        connect_async_tls_with_config(request, None, true, Some(connector)),
    )
    .await??;
    eprintln!("Agent {} connected", agent.credentials.agent_id);
    serve(ws, work).await
}

/// Session owns the attempt; losing the connection immediately drops its tree.
/// The bounded log channel applies backpressure to the command without blocking
/// incoming cancellations and heartbeat processing.
struct Attempt {
    id: String,
    seq: u64,
    cancel: Option<oneshot::Sender<()>>,
    log: mpsc::Receiver<String>,
    task: JoinHandle<io::Result<Option<i32>>>,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Attempt {
    fn start(work: &Path, id: String, argv: Vec<String>) -> Result<Self> {
        ensure!(
            !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
            "invalid attempt id"
        );
        let cwd = work.join(&id);
        let (cancel, stop) = oneshot::channel();
        let (tx, log) = mpsc::channel(32);
        let task = tokio::spawn(async move {
            std::fs::create_dir(&cwd)?;
            executor::execute(&argv, &cwd, tx, stop).await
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
            Err(error) => (None, Some(format!("command failed: {error}"))),
        };
        Ok(AgentMessage::Finished {
            attempt_id,
            exit_code,
            reason,
        })
    }
}

async fn serve<S>(mut ws: WebSocketStream<S>, work: &Path) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut beat = interval(Duration::from_secs(2));
    beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut lease = LEASE;
    let mut deadline = Instant::now() + lease;
    let mut active: Option<Attempt> = None;
    loop {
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
                match serde_json::from_str(&text)? {
                    ServerMessage::Heartbeat => deadline = Instant::now() + lease,
                    ServerMessage::Assign {attempt_id, command, lease_secs, ..} => {
                        ensure!(active.is_none(), "multiple concurrent assignments");
                        ensure!((1..=3600).contains(&lease_secs), "invalid lease duration");
                        lease = Duration::from_secs(lease_secs);
                        deadline = Instant::now() + lease;
                        active = Some(Attempt::start(work, attempt_id, command)?);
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

    #[tokio::test]
    async fn attempt_rejects_path_traversal_and_workspace_reuse() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Attempt::start(dir.path(), "../oops".into(), vec![]).is_err());
        std::fs::create_dir(dir.path().join("used")).unwrap();
        let mut job = Attempt::start(dir.path(), "used".into(), fixture("nonzero")).unwrap();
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
        let work = dir.path().to_owned();
        let (server, client) = tokio::io::duplex(8192);
        let mut server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
        let agent = tokio::spawn(async move { serve(client, &work).await });
        timeout(Duration::from_secs(8), async {
            let assign = ServerMessage::Assign {
                run_id: "r".into(),
                job_id: "j".into(),
                attempt_id: "a".into(),
                command: fixture("parent"),
                lease_secs: if disconnect { 15 } else { 2 },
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
                .open(dir.path().join("a/child.lock"))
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
