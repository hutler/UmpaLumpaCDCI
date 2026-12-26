//! CI outcome is deliberately separate from status/log retrieval.
use super::{Api, Pipeline, Run, display_pipeline, display_run};
use anyhow::Result;
use serde_json::json;
use smelter_protocol::Status;
use std::{process::ExitCode, time::Duration};
use uuid::Uuid;

enum Outcome {
    Run(Box<Run>),
    Pipeline(Box<Pipeline>),
    Error(&'static str, u8, Option<u16>),
}

async fn poll(api: &Api, id: Uuid, pipeline: bool) -> Outcome {
    let path = format!("{}/{id}", if pipeline { "pipelines" } else { "runs" });
    loop {
        let res = match api.get(&path).send().await {
            Err(_) => return Outcome::Error("connection_error", 7, None),
            Ok(r) if !r.status().is_success() => {
                return Outcome::Error("http_error", 8, Some(r.status().as_u16()));
            }
            Ok(r) => r,
        };
        let invalid = |e: reqwest::Error| {
            if e.is_decode() {
                Outcome::Error("invalid_response", 8, None)
            } else {
                Outcome::Error("connection_error", 7, None)
            }
        };
        if pipeline {
            match res.json::<Box<Pipeline>>().await {
                Err(e) => return invalid(e),
                Ok(p) if p.status.is_terminal() => return Outcome::Pipeline(p),
                _ => {}
            }
        } else {
            match res.json::<Box<Run>>().await {
                Err(e) => return invalid(e),
                Ok(r) if r.status.is_terminal() => return Outcome::Run(r),
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

pub(super) async fn execute(
    api: &Api,
    id: Uuid,
    pipeline: bool,
    timeout: Option<u32>,
    json: bool,
) -> Result<ExitCode> {
    let task = poll(api, id, pipeline);
    let result = if let Some(seconds) = timeout {
        tokio::time::timeout(Duration::from_secs(seconds.into()), task)
            .await
            .unwrap_or(Outcome::Error("timeout", 6, None))
    } else {
        task.await
    };
    let status = match result {
        Outcome::Run(run) => {
            if json {
                println!("{}", serde_json::to_string(&run)?);
            } else {
                display_run(&run);
            }
            run.status
        }
        Outcome::Pipeline(p) => {
            let status = p.status;
            display_pipeline(&p, json)?;
            status
        }
        Outcome::Error(reason, code, http) => {
            if json {
                let key = if pipeline { "pipeline_id" } else { "run_id" };
                println!(
                    "{}",
                    json!({(key):id.to_string(),"status":reason,"http_status":http})
                );
            } else {
                eprintln!(
                    "{id}  {reason}{}",
                    http.map(|s| format!(" (HTTP {s})")).unwrap_or_default()
                );
            }
            return Ok(ExitCode::from(code));
        }
    };
    Ok(ExitCode::from(match status {
        Status::Succeeded => 0,
        Status::Failed => 3,
        Status::Lost => 4,
        Status::Cancelled => 5,
        _ => unreachable!("wait returns only terminal states"),
    }))
}
