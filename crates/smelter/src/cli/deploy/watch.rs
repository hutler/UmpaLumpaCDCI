//! Retry read-only polls. Never replay a mutation or a transport request.
use super::{Api, deliver};
use anyhow::Result;
use std::{io, path::Path, time::Duration};
use uuid::Uuid;

fn transient(err: &anyhow::Error) -> bool {
    let Some(http) = err.downcast_ref::<reqwest::Error>() else {
        return false;
    };
    if let Some(status) = http.status() {
        return matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504);
    }
    if http.is_timeout() {
        return true;
    }
    err.chain()
        .filter_map(|cause| cause.downcast_ref::<io::Error>())
        .any(|e| {
            matches!(
                e.kind(),
                io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::NotConnected
                    | io::ErrorKind::NetworkUnreachable
                    | io::ErrorKind::HostUnreachable
                    | io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::BrokenPipe
            )
        })
}

pub(super) async fn run(api: &Api, dir: &Path, project: &str, interval_secs: u64) -> Result<()> {
    let mut backoff = 1;
    loop {
        let attempt = async {
            super::authorize(api).await?;
            deliver(api, dir, project, false).await
        }
        .await;
        let delay = match attempt {
            Ok(_) => {
                backoff = 1;
                Duration::from_secs(interval_secs)
            }
            Err(err) if transient(&err) => {
                let ms = backoff * 1000 + Uuid::new_v4().as_u128() as u64 % 1000;
                backoff = (backoff * 2).min(59);
                eprintln!("Server unavailable. Retrying read-only poll in {ms} ms.");
                Duration::from_millis(ms)
            }
            Err(err) => return Err(err),
        };
        tokio::time::sleep(delay).await;
    }
}
