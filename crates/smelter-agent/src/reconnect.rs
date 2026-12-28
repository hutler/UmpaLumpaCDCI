//! Retry transient failures without causing a herd of simultaneous reconnects.
use crate::{credentials::Agent, session, workspace::Worker};
use anyhow::{Result, ensure};
use ring::rand::{SecureRandom, SystemRandom};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Error as WsError;

#[derive(Default)]
pub struct Backoff {
    failures: u32,
    denied: u8,
}

impl Backoff {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn failure(&mut self, denied: bool) -> Result<Duration> {
        self.denied = if denied {
            self.denied.saturating_add(1)
        } else {
            0
        };
        ensure!(
            self.denied < 3,
            "Agent access denied repeatedly. Check the server address and re-enroll if registration was revoked. Keep agent.json private, move it outside the data directory and use a new --token-file."
        );
        let max = (2_000u64 << self.failures).min(30_000);
        self.failures = (self.failures + 1).min(4);
        let mut bytes = [0; 4];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| anyhow::anyhow!("reconnect jitter unavailable"))?;
        let jitter = u64::from(u32::from_ne_bytes(bytes)) % (max / 2);
        Ok(Duration::from_millis(max / 2 + jitter))
    }
}

pub async fn run(agent: &Agent, worker: &Worker) -> Result<()> {
    let mut retry = Backoff::default();
    loop {
        let err = session::connect(agent, worker, &mut retry).await.err();
        ensure!(
            agent.managed.is_none(),
            "Managed session closed. Enroll again with current PSina grants."
        );
        // Never print arbitrary HTTP response bodies or headers, including
        // reflected bearer tokens. Only handshake rejections count as denial.
        let denied = matches!(err.as_ref().and_then(|e|e.downcast_ref::<WsError>()),
            Some(WsError::Http(response)) if matches!(response.status().as_u16(),401|403));
        let delay = retry.failure(denied)?;
        let reason = if denied {
            "Agent access denied"
        } else {
            "Session unavailable. Check network, certificate and server"
        };
        eprintln!("{reason}. Reconnecting in {} ms.", delay.as_millis());
        tokio::time::sleep(delay).await;
    }
}

#[test]
fn retry_is_capped_and_stops_only_on_repeated_denials() -> Result<()> {
    let mut b = Backoff::default();
    for max in [2, 4, 8, 16, 30, 30, 30] {
        let delay = b.failure(false)?;
        assert!(delay >= Duration::from_secs(max / 2) && delay < Duration::from_secs(max));
    }
    b.reset();
    assert!(b.failure(true)? < Duration::from_secs(2));
    b.failure(true)?;
    b.failure(false)?;
    b.failure(true)?;
    b.failure(true)?;
    b.reset();
    b.failure(true)?;
    b.failure(true)?;
    assert!(b.failure(true).is_err());
    Ok(())
}
