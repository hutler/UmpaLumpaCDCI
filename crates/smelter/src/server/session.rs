use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use axum::extract::ws::{Message, WebSocket};
use smelter_protocol::{AgentMessage, ServerMessage, Status};
use tokio::{
    fs::File,
    io::AsyncWriteExt,
    time::{Instant, sleep_until, timeout},
};

use super::{App, Shared, artifacts, store::Dispatch};

const LEASE: Duration = Duration::from_secs(15);

struct Attempt {
    id: String,
    run_id: String,
    next: u64,
    written: u64,
    log: Option<File>,
    cancelling: bool,
    deadline: Option<Instant>,
}

impl Attempt {
    async fn append(&mut self, seq: u64, text: &str) -> Result<bool> {
        if seq < self.next {
            return Ok(false);
        }
        ensure!(seq == self.next, "log sequence gap");
        let file = self.log.as_mut().context("missing log file")?;
        file.write_all(text.as_bytes()).await?;
        file.flush().await?;
        self.written += text.len() as u64;
        self.next += 1;
        Ok(true)
    }
}

pub(super) async fn handle(mut socket: WebSocket, app: Shared, agent: String) {
    if !app.online.lock().await.insert(agent.clone()) {
        return;
    }
    let mut active = None;
    if let Err(error) = session(&mut socket, &app, &agent, &mut active).await {
        eprintln!("agent {agent} disconnected: {error:#}");
    }
    if let Some(attempt) = active
        && let Err(error) = app.store.lost(&attempt.id).await
    {
        eprintln!("cannot mark attempt {} lost: {error:#}", attempt.id);
    }
    if let Err(error) = app.store.report(&agent, None).await {
        eprintln!("cannot clear capabilities for agent {agent}: {error:#}");
    }
    app.store.end_contact(&agent).await;
    app.online.lock().await.remove(&agent);
    app.changes.send_replace(());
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
    // Until the first frame a dedicated review worker is indistinguishable
    // from an M0 worker. Never hand it a trusted command during registration.
    let mut ready = false;
    let mut refresh = false;
    let mut awaiting = false;
    let mut fresh = false;
    loop {
        if ready && refresh && !awaiting {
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
                    job.deadline = Some(Instant::now() + LEASE);
                }
            } else {
                let held = std::mem::take(&mut fresh);
                let run = match app.store.dispatch(agent, held).await? {
                    Dispatch::Refresh => {
                        awaiting = true;
                        send(socket, ServerMessage::RefreshExtensions).await?;
                        continue;
                    }
                    Dispatch::Idle => {
                        if held {
                            send(socket, ServerMessage::ReleaseExtensions).await?;
                            app.changes.send_replace(());
                        }
                        continue;
                    }
                    Dispatch::Assign(run) => run,
                };
                let attempt_id = run.attempt_id.context("missing attempt id")?;
                // Install cleanup before any file or network operation can fail.
                let job = active.insert(Attempt {
                    id: attempt_id.clone(),
                    run_id: run.run_id.clone(),
                    log: None,
                    next: 0,
                    written: 0,
                    cancelling: false,
                    deadline: None,
                });
                let assignment = app.store.assignment(&run.run_id).await?;
                job.deadline = assignment
                    .as_ref()
                    .map(|plan| Instant::now() + Duration::from_secs(plan.timeout_secs));
                job.log = Some(File::create_new(app.store.log_path(&run.run_id)).await?);
                send(
                    socket,
                    ServerMessage::Assign {
                        run_id: run.run_id,
                        job_id: run.job_id,
                        attempt_id,
                        command: run.command,
                        lease_secs: LEASE.as_secs(),
                        job: assignment,
                    },
                )
                .await?;
                // Other agents may have deferred work to this now-busy slot.
                app.changes.send_replace(());
            }
        }
        let job_deadline = active.as_ref().and_then(|job| job.deadline);
        let frame = tokio::select! {
            biased;
            _ = sleep_until(deadline) => bail!("heartbeat expired"),
            _ = sleep_until(job_deadline.unwrap_or(deadline)), if job_deadline.is_some() => {
                let job=active.as_mut().context("missing active job")?;
                ensure!(!job.cancelling,"agent ignored cancellation");
                app.store.timeout(&job.id).await?;
                refresh=true;
                continue;
            }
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
            AgentMessage::Hello { capabilities } => {
                app.store.report(agent, Some(&capabilities)).await?;
                app.store.contact_received(agent).await;
                ready = true;
                refresh = true;
                app.changes.send_replace(());
            }
            AgentMessage::Ready { capabilities } => {
                ensure!(
                    awaiting && capabilities.extension_registry.is_some(),
                    "unexpected registry confirmation"
                );
                app.store.report(agent, Some(&capabilities)).await?;
                app.store.contact_received(agent).await;
                awaiting = false;
                fresh = true;
                refresh = true;
            }
            AgentMessage::Heartbeat => {
                if !ready {
                    // Legacy M0 workers start with a heartbeat and have no Hello.
                    ready = true;
                    refresh = true;
                }
                if !awaiting {
                    deadline = Instant::now() + LEASE;
                }
                send(socket, ServerMessage::Heartbeat).await?;
                app.store.contact_received(agent).await;
            }
            AgentMessage::Log {
                attempt_id,
                seq,
                text,
            } => {
                if let Some(job) = active.as_mut().filter(|job| job.id == attempt_id) {
                    #[cfg(feature = "log-timing")]
                    let start = std::time::Instant::now();
                    if !job.append(seq, &text).await? {
                        continue;
                    }
                    #[cfg(feature = "log-timing")]
                    app.store.log_timing.record(&job.run_id, job.written, start);
                    if app.store.use_tails() {
                        app.store.tails.publish(&job.run_id, job.written, &text);
                    }
                }
            }
            AgentMessage::Finished {
                attempt_id,
                exit_code,
                reason,
                acceleration,
            } => {
                if let Some(job) = active.as_ref().filter(|job| job.id == attempt_id) {
                    // A delayed write failure (e.g. ENOSPC) must not commit a successful run.
                    job.log
                        .as_ref()
                        .context("missing log file")?
                        .sync_data()
                        .await?;
                    let mut reason = reason.as_deref();
                    if !job.cancelling {
                        let gate = artifacts::assess(
                            &app.store,
                            &job.run_id,
                            exit_code == Some(0) && reason.is_none(),
                        )
                        .await?;
                        reason = reason.or(gate);
                    }
                    app.store
                        .finish_attempt(&attempt_id, exit_code, reason, acceleration.as_ref())
                        .await?;
                    *active = None;
                    refresh = true;
                    app.changes.send_replace(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn full_disk_never_advances_log_sequence() -> Result<()> {
        let mut job = Attempt {
            id: "attempt".into(),
            run_id: "run".into(),
            next: 0,
            written: 0,
            log: Some(File::options().write(true).open("/dev/full").await?),
            cancelling: false,
            deadline: None,
        };
        let error = job
            .append(0, "not durable")
            .await
            .expect_err("expected ENOSPC");
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::StorageFull
        );
        assert_eq!(job.next, 0);
        assert_eq!(job.written, 0);
        Ok(())
    }

    #[tokio::test]
    async fn duplicate_log_chunks_are_ignored_and_gaps_are_errors() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("log");
        let mut job = Attempt {
            id: "attempt".to_owned(),
            run_id: "run".to_owned(),
            next: 0,
            written: 0,
            log: Some(File::create_new(&path).await?),
            cancelling: false,
            deadline: None,
        };
        assert!(job.append(0, "α").await?);
        assert!(!job.append(0, "duplicate").await?);
        assert!(job.append(1, "β").await?);
        assert_eq!(job.written, 4);
        assert!(job.append(3, "missing a chunk").await.is_err());
        assert_eq!(tokio::fs::read_to_string(path).await?, "αβ");
        Ok(())
    }
}
