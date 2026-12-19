use super::{Api, State, response};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

#[derive(clap::Args, Serialize)]
pub(in crate::cli) struct Query {
    project: String,
    #[arg(long, value_parser=clap::value_parser!(u8).range(1..=100))]
    limit: Option<u8>,
    #[arg(long,value_parser=clap::value_parser!(i64).range(1..))]
    before: Option<i64>,
    #[arg(long)]
    target: Option<String>,
    #[arg(long)]
    assignment: Option<String>,
    #[arg(long)]
    operation: Option<String>,
}

impl Query {
    pub(super) async fn get(&self, api: &Api) -> Result<Value> {
        if self.limit.is_none()
            && self.before.is_none()
            && (self.target.is_some() || self.assignment.is_some() || self.operation.is_some())
        {
            // A 1.0.5 server silently ignores filters on the legacy array endpoint.
            super::load(api, &self.project).await?;
        }
        let out: Value = response(api.get("deployments/history").query(self)).await?;
        if self.limit.is_some() || self.before.is_some() {
            ensure!(
                out["items"].is_array(),
                "upgrade the server for paginated history"
            );
        }
        Ok(out)
    }
}

/// A verified receipt for A must not depend on who currently holds QA.
pub(super) async fn lookup(
    api: &Api,
    mut state: State,
    id: &str,
    operation: Option<Uuid>,
) -> Result<State> {
    let query = Query {
        project: state.target.project.clone(),
        target: Some(state.target.id.clone()),
        assignment: Some(id.to_string()),
        operation: operation.map(|op| op.to_string()),
        limit: Some(1),
        before: None,
    };
    let page = query.get(api).await?;
    let item = &page["items"][0];
    ensure!(item.is_object(), "no deployment for this assignment");
    if state.target.extension.is_some() {
        state.target = state
            .target
            .historical(serde_json::from_value(item["extension"].clone())?)?;
    }
    state.run_id = item["run_id"].as_str().map(str::to_owned);
    state.attempt_id = item["attempt_id"].as_str().map(str::to_owned);
    ensure!(
        item["target"] == state.target.id
            && item["assignment"] == id
            && item["fingerprint"] == state.target.fingerprint,
        "profile changed since publication"
    );
    state.operation = Some(
        item["operation"]
            .as_str()
            .context("missing operation")?
            .to_owned(),
    );
    ensure!(
        query.operation.is_none() || state.operation == query.operation,
        "wrong operation"
    );
    state.status = item["status"]
        .as_str()
        .context("missing status")?
        .to_owned();
    state.remote_id = item["remote_id"].as_str().map(str::to_owned);
    state.assignment = Some(id.to_owned());
    Ok(state)
}
