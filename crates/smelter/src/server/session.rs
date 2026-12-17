use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use axum::extract::ws::{Message, WebSocket};
use smelter_protocol::{AgentMessage, ServerMessage, Status};
use tokio::{
    fs::File,
    io::AsyncWriteExt,
    time::{Instant, sleep_until, timeout},
};

use super::{App, Shared};

const LEASE: Duration = Duration::from_secs(15);

struct Attempt {
    id: String,
    run_id: String,
    next: u64,
    log: Option<File>,
    cancelling: bool,
}

impl Attempt {
    async fn append(&mut self, seq: u64, text: &str) -> Result<()> {
        if seq < self.next {
            return Ok(());
        }
        ensure!(seq == self.next, "log sequence gap");
        let file = self.log.as_mut().context("missing log file")?;
        file.write_all(text.as_bytes()).await?;
        file.flush().await?;
        self.next += 1;
        Ok(())
    }
}

pub(super) async fn handle(mut socket: WebSocket, app: Shared, agent: String) {
    let mut active = None;
    if let Err(error) = session(&mut socket, &app, &agent, &mut active).await {
        eprintln!("agent {agent} disconnected: {error:#}");
    }
    if let Some(attempt) = active {
        if let Err(error) = app.store.lost(&attempt.id).await {
            eprintln!("cannot mark attempt {} lost: {error:#}", attempt.id);
        }
        app.changes.send_replace(());
    }
}

async fn send(socket: &mut WebSocket, message: ServerMessage) -> Result<()> {
    let text = serde_json::to_string(&message)?;
    timeout(LEASE, socket.send(Message::Text(text.into()))).await??;
    Ok(())
}

async fn session(
    socket: &mut WebSocket,
    app: &App,
    agent: &str,
    active: &mut Option<Attempt>,
) -> Result<()> {
    let mut changes = app.changes.subscribe();
    let mut deadline = Instant::now() + LEASE;
    let mut refresh = true;
    loop {
        if refresh {
            refresh = false;
            if let Some(job) = active {
                if !job.cancelling
                    && app
                        .store
                        .get(&job.run_id)
                        .await?
                        .context("missing run")?
                        .status
                        == Status::Cancelling
                {
                    send(
                        socket,
                        ServerMessage::Cancel {
                            attempt_id: job.id.clone(),
                        },
                    )
                    .await?;
                    job.cancelling = true;
                }
            } else if let Some(run) = app.store.assign(agent).await? {
                let attempt_id = run.attempt_id.context("missing attempt id")?;
                // Install cleanup before any file or network operation can fail.
                let job = active.insert(Attempt {
                    id: attempt_id.clone(),
                    run_id: run.run_id.clone(),
                    log: None,
                    next: 0,
                    cancelling: false,
                });
                job.log = Some(File::create_new(app.store.log_path(&run.run_id)).await?);
                send(
                    socket,
                    ServerMessage::Assign {
                        run_id: run.run_id,
                        job_id: run.job_id,
                        attempt_id,
                        command: run.command,
                        lease_secs: LEASE.as_secs(),
                    },
                )
                .await?;
            }
        }
        let frame = tokio::select! {
            _ = sleep_until(deadline) => bail!("heartbeat expired"),
            result = changes.changed() => {
                result?;
                refresh = true;
                continue;
            }
            frame = socket.recv() => frame.context("socket closed")??,
        };
        let text = match frame {
            Message::Text(text) => text,
            Message::Close(_) => return Ok(()),
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Binary(_) => bail!("expected a text frame"),
        };
        match serde_json::from_str(&text)? {
            AgentMessage::Heartbeat => {
                deadline = Instant::now() + LEASE;
                send(socket, ServerMessage::Heartbeat).await?;
            }
            AgentMessage::Log {
                attempt_id,
                seq,
                text,
            } => {
                if let Some(job) = active.as_mut().filter(|job| job.id == attempt_id) {
                    job.append(seq, &text).await?;
                }
            }
            AgentMessage::Finished {
                attempt_id,
                exit_code,
                reason,
            } => {
                if active.as_ref().is_some_and(|job| job.id == attempt_id) {
                    app.store
                        .finish(&attempt_id, exit_code, reason.as_deref())
                        .await?;
                    *active = None;
                    refresh = true;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn duplicate_log_chunks_are_ignored_and_gaps_are_errors() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("log");
        let mut job = Attempt {
            id: "attempt".to_owned(),
            run_id: "run".to_owned(),
            next: 0,
            log: Some(File::create_new(&path).await?),
            cancelling: false,
        };
        job.append(0, "α").await?;
        job.append(0, "duplicate").await?;
        job.append(1, "β").await?;
        assert!(job.append(3, "missing a chunk").await.is_err());
        assert_eq!(tokio::fs::read_to_string(path).await?, "αβ");
        Ok(())
    }
}
