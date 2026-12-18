//! Optional model advisory service. No VCS, filesystem writes, build actions
//! or retries are exposed to the provider. All accounting precedes HTTP.
mod prompt;
#[cfg(test)]
mod tests;

use super::Error;
use anyhow::{Result, ensure};
use axum::http::StatusCode;
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::SqlitePool;
use std::{fs, path::Path, time::Duration};

const DISABLED: Error = Error(StatusCode::SERVICE_UNAVAILABLE, "AI is disabled");
const LIMIT: Error = Error(StatusCode::TOO_MANY_REQUESTS, "AI budget exhausted");
const UNAVAILABLE: Error = Error(
    StatusCode::BAD_GATEWAY,
    "AI response unavailable or invalid",
);
const REJECTED: Error = Error(
    StatusCode::BAD_REQUEST,
    "Use a short question without secrets, code, paths or URLs",
);
const ACCOUNTING: Error = Error(StatusCode::SERVICE_UNAVAILABLE, "AI accounting unavailable");

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Provider {
    Local,
    Openai,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    provider: Provider,
    endpoint: String,
    model: String,
    token_file: Option<String>,
    daily_requests: u32,
    per_run: u32,
    daily_tokens: u32,
    max_tokens: u32,
}

struct Service {
    config: Config,
    client: Client,
    token: Option<String>,
    pool: SqlitePool,
}

#[derive(Default)]
pub(super) struct Model(Option<Service>);

#[derive(Serialize)]
pub(super) struct Answer {
    pub hypothesis: String,
    pub yaml: Option<String>,
    pub remaining_requests: u32,
}

impl Model {
    pub(super) fn enabled(&self) -> bool {
        self.0.is_some()
    }

    pub(super) async fn load(dir: &Path, pool: SqlitePool) -> Self {
        if !dir.join("ai.json").exists() {
            return Self::default();
        }
        match Service::load(dir, pool).await {
            Ok(service) => Self(Some(service)),
            Err(_) => {
                // Config/transport errors can contain credentials. CI and parsers
                // must still start, including when the credential is missing.
                eprintln!("AI disabled. Check ai.json, ai.token and storage.");
                Self::default()
            }
        }
    }

    pub(super) async fn ask(
        &self,
        run_id: &str,
        report: &Value,
        question: &str,
        yaml: bool,
    ) -> Result<Answer, Error> {
        let service = self.0.as_ref().ok_or(DISABLED)?;
        if service.token.as_ref().is_some_and(|t| question.contains(t)) {
            return Err(REJECTED);
        }
        let body = prompt::request(&service.config, report, question, yaml)?;
        // Reserve the entire reply and a conservative UTF-8 byte budget for
        // input and chat formatting. No dependence on provider usage reporting.
        let cost = body.len() as i64 + 128 + i64::from(service.config.max_tokens);
        let remaining_requests = service.reserve(run_id, cost).await?;
        let answer = service.complete(body).await?;
        if yaml {
            let proposal = prompt::proposal(&answer).ok_or(UNAVAILABLE)?;
            Ok(Answer {
                hypothesis: "AI proposal for review only. No changes applied.".into(),
                yaml: Some(proposal),
                remaining_requests,
            })
        } else {
            Ok(Answer {
                hypothesis: answer,
                yaml: None,
                remaining_requests,
            })
        }
    }
}

impl Service {
    async fn load(dir: &Path, pool: SqlitePool) -> Result<Self> {
        let config: Config = serde_json::from_slice(&fs::read(dir.join("ai.json"))?)?;
        let url = Url::parse(&config.endpoint)?;
        let local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
        ensure!(
            url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && (url.scheme() == "https" || (local && url.scheme() == "http"))
                && (config.provider != Provider::Local || local)
                && url.path().ends_with("/chat/completions"),
            "invalid chat endpoint"
        );
        ensure!(
            !config.model.trim().is_empty()
                && config.model.len() <= 256
                && !config.model.chars().any(char::is_control)
                && (1..=8192).contains(&config.max_tokens),
            "invalid model settings"
        );
        let token = if let Some(file) = &config.token_file {
            ensure!(file == "ai.token", "expected ai.token");
            let path = dir.join(file);
            ensure!(
                path.symlink_metadata()?.is_file(),
                "expected dedicated token file"
            );
            let key = fs::read_to_string(path)?.trim().to_owned();
            ensure!(
                !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic()),
                "invalid AI token"
            );
            for name in super::ROLE_TOKENS {
                let path = dir.join(name);
                ensure!(
                    !path.try_exists()? || fs::read_to_string(path)?.trim() != key,
                    "reused server credential"
                );
            }
            Some(key)
        } else {
            ensure!(config.provider == Provider::Local, "missing API token");
            None
        };
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(90))
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS ai_budget (
            bucket TEXT PRIMARY KEY NOT NULL, calls INTEGER NOT NULL, units INTEGER NOT NULL
        )",
        )
        .execute(&pool)
        .await?;
        Ok(Self {
            config,
            token,
            client,
            pool,
        })
    }

    async fn reserve(&self, run_id: &str, cost: i64) -> Result<u32, Error> {
        let mut tx = self.pool.begin().await.map_err(|_| ACCOUNTING)?;
        let limits = &self.config;
        // Use SQLite's clock (UTC). The first write serializes callers. Both
        // counters roll back if either limit would be exceeded.
        let (calls, units): (i64, i64) = sqlx::query_as(
            "INSERT INTO ai_budget VALUES ('day/' || (unixepoch() / 86400),1,?)
             ON CONFLICT(bucket) DO UPDATE SET calls=calls+1,units=units+excluded.units
             RETURNING calls,units",
        )
        .bind(cost)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| ACCOUNTING)?;
        if calls > i64::from(limits.daily_requests) || units > i64::from(limits.daily_tokens) {
            return Err(LIMIT);
        }
        let run_calls: i64 = sqlx::query_scalar(
            "INSERT INTO ai_budget VALUES ('run/' || ?,1,0)
             ON CONFLICT(bucket) DO UPDATE SET calls=calls+1 RETURNING calls",
        )
        .bind(run_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| ACCOUNTING)?;
        if run_calls > i64::from(limits.per_run) {
            return Err(LIMIT);
        }
        tx.commit().await.map_err(|_| ACCOUNTING)?;
        Ok((limits.daily_requests - calls as u32).min(limits.per_run - run_calls as u32))
    }

    async fn complete(&self, body: Vec<u8>) -> Result<String, Error> {
        let mut request = self
            .client
            .post(&self.config.endpoint)
            .header("content-type", "application/json")
            .body(body);
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        let mut response = request.send().await.map_err(|_| UNAVAILABLE)?;
        if !response.status().is_success() {
            return Err(UNAVAILABLE);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| UNAVAILABLE)? {
            if bytes.len() + chunk.len() > 128 * 1024 {
                return Err(UNAVAILABLE);
            }
            bytes.extend_from_slice(&chunk);
        }
        let reply: Value = serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)?;
        let choice = &reply["choices"][0];
        if !choice["finish_reason"].is_null() && choice["finish_reason"] != "stop" {
            return Err(UNAVAILABLE);
        }
        let text = choice["message"]["content"]
            .as_str()
            .ok_or(UNAVAILABLE)?
            .trim();
        if text.is_empty()
            || text.len() > 32 * 1024
            || self.token.as_ref().is_some_and(|t| text.contains(t))
        {
            return Err(UNAVAILABLE);
        }
        Ok(text.to_owned())
    }
}
