//! Trusted server policy. Hooks acknowledge only after a durable inbox write.
//! Polling and hooks feed the same immutable identities. Scheduling the pipeline,
//! binding checks and consuming a target are one SQLite transaction.
mod providers;
#[cfg(test)]
mod tests;

use super::{Error, Shared, Store, UNAUTHORIZED, checks, store::digest};
use crate::config::Pin;
use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::Bytes,
    extract::Path as Id,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use sqlx::SqlitePool;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::Notify, time::Instant};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    triggers: Vec<Trigger>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    GithubPush,
    GithubPr,
    LodeRevision,
    LodeShelf,
    Schedule,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Trigger {
    id: String,
    file: PathBuf,
    name: Option<String>,
    #[serde(default)]
    params: Vec<String>,
    kind: Kind,
    #[serde(default)]
    api: String,
    #[serde(default)]
    repository: String,
    #[serde(default)]
    branch: String,
    #[serde(default)]
    source: String,
    publisher: Option<String>,
    check: Option<String>,
    read_token_file: Option<PathBuf>,
    secret_file: Option<PathBuf>,
    poll_secs: Option<u64>,
    every_secs: Option<u64>,
    #[serde(default)]
    after: i64,
}

impl Trigger {
    fn github(&self) -> bool {
        matches!(self.kind, Kind::GithubPush | Kind::GithubPr)
    }

    fn validate(&mut self, publishers: &[checks::Publisher]) -> Result<()> {
        fn part(s: &str) -> bool {
            !matches!(s, "" | "." | "..")
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        }
        ensure!(part(&self.id), "invalid trigger id");
        if self.kind == Kind::Schedule {
            ensure!(
                matches!(self.every_secs, Some(1..=31_536_000))
                    && self.secret_file.is_none()
                    && self.read_token_file.is_none()
                    && self.poll_secs.is_none()
                    && self.check.is_none()
                    && self.publisher.is_none()
                    && self.repository.is_empty()
                    && self.source.is_empty()
                    && self.branch.is_empty()
                    && self.api.is_empty()
                    && self.after == 0,
                "schedule requires only a local pipeline and every_secs in 1..31536000"
            );
            return Ok(());
        }
        ensure!(
            self.every_secs.is_none()
                && self.after >= 0
                && (!self.github() || self.after == 0)
                && self.poll_secs.is_none_or(|s| (1..=86_400).contains(&s))
                && (self.secret_file.is_some() || self.poll_secs.is_some())
                && !self.source.is_empty()
                && !self.branch.trim().is_empty(),
            "need source, branch and secret_file or poll_secs in 1..86400"
        );
        if self.github() && self.api.is_empty() {
            self.api = "https://api.github.com".into();
        }
        self.api = self.api.trim_end_matches('/').to_owned();
        let url = url::Url::parse(&self.api)?;
        let local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
        ensure!(
            (url.scheme() == "https" || (local && url.scheme() == "http"))
                && url.origin().ascii_serialization() == self.api,
            "api must be a bare HTTPS origin (HTTP allowed on loopback)"
        );
        if self.github() {
            ensure!(
                (local || self.api == "https://api.github.com")
                    && self
                        .repository
                        .split_once('/')
                        .is_some_and(|(o, r)| part(o) && part(r)),
                "expected GitHub owner/repository"
            );
        } else {
            ensure!(
                part(&self.repository) && self.read_token_file.is_some(),
                "Lode needs a depot and read_token_file"
            );
        }
        if matches!(self.kind, Kind::GithubPr | Kind::LodeShelf) {
            let provider = if self.github() { "github" } else { "lode" };
            ensure!(
                publishers
                    .iter()
                    .any(|p| Some(&p.id) == self.publisher.as_ref()
                        && p.provider == provider
                        && p.api == self.api),
                "review triggers need a matching publisher for this API"
            );
            let name = self.check.as_deref().context("missing check name")?;
            ensure!(
                !name.is_empty()
                    && name.len() <= 100
                    && name.bytes().all(|b| b.is_ascii_lowercase()
                        || b.is_ascii_digit()
                        || b"-_/.".contains(&b)),
                "invalid check name"
            );
        } else {
            ensure!(
                self.publisher.is_none() && self.check.is_none(),
                "checks require a PR or shelf"
            );
        }
        Ok(())
    }

    // Rotating a token or changing the polling period must not replay old work.
    fn scope(&self) -> Result<String> {
        Ok(digest(&serde_json::to_string(&(
            &self.file,
            &self.name,
            &self.params,
            self.kind,
            &self.api,
            &self.repository,
            &self.source,
            &self.branch,
            &self.check,
            self.every_secs,
        ))?))
    }
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
enum Target {
    Revision {
        rev: u64,
    },
    Shelf {
        id: u64,
        version: u64,
        base: u64,
    },
    Push {
        head: String,
    },
    Pr {
        number: u64,
        base: String,
        head: String,
    },
    Schedule {
        slot: u64,
    },
}

struct Worker {
    config: Trigger,
    scope: String,
    client: reqwest::Client,
    token: Option<String>,
    secret: Option<String>,
    wake: Notify,
}

pub(super) async fn start(app: Shared, dir: &Path) -> Result<Router<Shared>> {
    sqlx::raw_sql(include_str!("events.sql"))
        .execute(&app.store.pool)
        .await?;
    let path = dir.join("events.json");
    if !path.try_exists()? {
        return Ok(Router::new());
    }
    let settings: Settings = serde_json::from_slice(&fs::read(path)?)?;
    let publishers = checks::load(dir)?;
    let model_token = super::model_token_digest(dir)?;
    let mut ids = HashSet::new();
    let mut scopes = HashSet::new();
    let mut destinations = HashSet::new();
    let mut hooks = HashMap::new();
    let client = reqwest::Client::builder()
        .user_agent("Smelter")
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()?;
    for mut config in settings.triggers {
        config
            .validate(&publishers)
            .with_context(|| format!("trigger {}", config.id))?;
        ensure!(ids.insert(config.id.clone()), "duplicate trigger id");
        // A provider associates the result with a commit/shelf and check
        // name, irrespective of branch or local YAML file.
        if let Some(check) = &config.check {
            let repo = if config.github() {
                config.repository.to_ascii_lowercase()
            } else {
                config.repository.clone()
            };
            ensure!(
                destinations.insert((config.github(), config.api.clone(), repo, check.clone())),
                "multiple triggers would overwrite the same external check {check}"
            );
        }
        config.file = dir.join(&config.file).canonicalize()?;
        config.params.sort();
        let scope = config.scope()?;
        ensure!(
            scopes.insert(scope.clone()),
            "duplicate pipeline trigger, configure hook and polling on the same entry"
        );
        let read = |file: &PathBuf| -> Result<String> {
            let value = fs::read_to_string(dir.join(file))?.trim().to_owned();
            let hash = digest(&value);
            ensure!(
                !value.is_empty()
                    && hash != app.admin
                    && hash != app.reader
                    && !app.access.is_role_token(&hash)
                    && model_token.as_ref() != Some(&hash)
                    && !publishers.iter().any(|p| p.token_fingerprint == hash),
                "invalid or reused event credential"
            );
            Ok(value)
        };
        let token = config.read_token_file.as_ref().map(read).transpose()?;
        let secret = config.secret_file.as_ref().map(read).transpose()?;
        ensure!(
            secret
                .as_ref()
                .is_none_or(|s| s.len() >= 16 && Some(s) != token.as_ref()),
            "webhook secret needs at least 16 bytes, distinct from the read token"
        );
        let worker = Worker {
            scope,
            config,
            client: client.clone(),
            token,
            secret,
            wake: Notify::new(),
        };
        hooks.insert(worker.config.id.clone(), Arc::new(worker));
    }
    for worker in hooks.values() {
        tokio::spawn(worker.clone().run(app.clone()));
    }
    let hooks = Arc::new(hooks);
    Ok(Router::new().route(
        "/hooks/{id}",
        post(move |Id(id): Id<String>, headers: HeaderMap, body: Bytes| {
            let hooks = hooks.clone();
            let app = app.clone();
            async move {
                let worker = hooks.get(&id).ok_or(UNAUTHORIZED)?;
                worker.webhook(&app.store.pool, &headers, &body).await
            }
        }),
    ))
}

fn signed(secret: &str, body: &[u8], signature: &str) -> bool {
    let Some(hex) = signature.strip_prefix("sha256=") else {
        return false;
    };
    let mut tag = [0; 32];
    if hex::decode_to_slice(hex, &mut tag).is_err() {
        return false;
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key");
    mac.update(body);
    mac.verify_slice(&tag).is_ok()
}

impl Worker {
    async fn webhook(
        &self,
        pool: &SqlitePool,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<StatusCode, Error> {
        let secret = self.secret.as_deref().ok_or(UNAUTHORIZED)?;
        let (signature, delivery) = if self.config.github() {
            ("x-hub-signature-256", "x-github-delivery")
        } else {
            ("x-lode-signature", "x-lode-delivery")
        };
        let get = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .ok_or(UNAUTHORIZED)
        };
        if !signed(secret, body, get(signature)?) {
            return Err(UNAUTHORIZED);
        }
        let id = get(delivery)?;
        if id.is_empty() || id.len() > 128 {
            return Err(Error(StatusCode::BAD_REQUEST, "invalid delivery id"));
        }
        let bad = || Error(StatusCode::BAD_REQUEST, "invalid webhook payload");
        let event = serde_json::from_slice(body).map_err(|_| bad())?;
        let Some(target) = self.config.parse_event(&event).map_err(|_| bad())? else {
            return Ok(StatusCode::NO_CONTENT);
        };
        if !enqueue(pool, &self.scope, &target, Some(id)).await? {
            return Err(Error(
                StatusCode::CONFLICT,
                "delivery id reused with another target",
            ));
        }
        self.wake.notify_one();
        Ok(StatusCode::ACCEPTED)
    }

    async fn run(self: Arc<Self>, app: Shared) {
        let wait = self.config.poll_secs.or(self.config.every_secs);
        let mut next = Instant::now();
        loop {
            let mut cursor = None;
            if let Some(period) = wait.filter(|_| Instant::now() >= next) {
                let delay = if self.config.kind == Kind::Schedule {
                    // Align periodic runs to the UTC slots used for deduplication
                    // rather than drifting by the time spent polling.
                    let elapsed = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default();
                    Duration::from_secs(period - elapsed.as_secs() % period)
                        .saturating_sub(Duration::from_nanos(elapsed.subsec_nanos().into()))
                } else {
                    Duration::from_secs(period)
                };
                next = Instant::now() + delay;
                match self.poll(&app.store.pool).await {
                    Ok(after) => cursor = after,
                    Err(e) => eprintln!("trigger {} poll: {e:#}", self.config.id),
                }
            }
            if let Err(e) = self.drain(&app, cursor).await {
                eprintln!("trigger {} queue: {e:#}", self.config.id);
            }
            // Recheck failed deliveries even when hook-only and no new events arrive.
            let delay = if wait.is_some() {
                next.saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(30))
            } else {
                Duration::from_secs(30)
            };
            tokio::select! {
                _ = self.wake.notified() => {},
                _ = tokio::time::sleep(delay) => {},
            }
        }
    }

    async fn drain(&self, app: &Shared, cursor: Option<i64>) -> Result<()> {
        let pool = &app.store.pool;
        let targets = sqlx::query_scalar::<_, String>(
            "SELECT target FROM event_targets WHERE scope=? AND pipeline_id IS NULL AND skipped=0 ORDER BY rowid"
        ).bind(&self.scope).fetch_all(pool).await?;
        let mut failures = 0;
        for key in targets {
            if let Err(e) = self.process(app, &key).await {
                failures += 1;
                eprintln!("trigger {} pending target {}: {e:#}", self.config.id, key);
            }
        }
        ensure!(
            failures == 0,
            "{failures} pending event(s), cursor unchanged"
        );
        if let Some(after) = cursor {
            sqlx::query("INSERT INTO event_cursors(scope,after_id) VALUES(?,?)
                ON CONFLICT(scope) DO UPDATE SET after_id=excluded.after_id WHERE excluded.after_id>after_id")
                .bind(&self.scope).bind(after).execute(pool).await?;
        }
        Ok(())
    }

    async fn process(&self, app: &Shared, key: &str) -> Result<()> {
        let store = &app.store;
        let Some((pin, check)) = self.resolve(serde_json::from_str(key)?).await? else {
            sqlx::query("UPDATE event_targets SET skipped=1 WHERE scope=? AND target=? AND pipeline_id IS NULL")
                .bind(&self.scope).bind(key).execute(&store.pool).await?;
            eprintln!("trigger {} skipped superseded target {key}", self.config.id);
            return Ok(());
        };
        let c = &self.config;
        let (file, name, params) = (c.file.clone(), c.name.clone(), c.params.clone());
        let plan = tokio::task::spawn_blocking(move || {
            crate::config::triggered(&file, name.as_deref(), &params, pin)
        })
        .await??;
        if c.kind != Kind::Schedule {
            ensure!(
                plan.sources.iter().any(|s| s.path == c.source
                    && s.branch == c.branch
                    && (s.url.trim_end_matches('/') == c.source_url()
                        || (c.github() && format!("{}.git", s.url) == c.source_url()))),
                "source does not match trigger repository, path or branch"
            );
        }
        let mut tx = store.pool.begin().await?;
        let pipeline = Store::submit_tx(&mut tx, plan).await?;
        let row = sqlx::query(
            "UPDATE event_targets SET pipeline_id=? WHERE scope=? AND target=? AND pipeline_id IS NULL AND skipped=0"
        ).bind(&pipeline.pipeline_id).bind(&self.scope).bind(key).execute(&mut *tx).await?;
        if row.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(());
        }
        if let Some(target) = check {
            let publisher = c.publisher.as_deref().context("missing publisher")?;
            checks::enqueue(&mut tx, &pipeline.pipeline_id, &target, publisher).await?;
        }
        tx.commit().await?;
        app.changes.send_replace(());
        Ok(())
    }
}

async fn enqueue(
    pool: &SqlitePool,
    scope: &str,
    target: &Target,
    delivery: Option<&str>,
) -> Result<bool> {
    let key = serde_json::to_string(target)?;
    let mut tx = pool.begin().await?;
    // A force-push or reopen can make an unbuilt, skipped PR current again.
    // Already submitted pipelines remain immutable.
    sqlx::query(
        "INSERT INTO event_targets(scope,target) VALUES(?,?)
        ON CONFLICT(scope,target) DO UPDATE SET skipped=0
        WHERE ? AND skipped=1 AND pipeline_id IS NULL",
    )
    .bind(scope)
    .bind(&key)
    .bind(matches!(target, Target::Pr { .. }))
    .execute(&mut *tx)
    .await?;
    if let Some(id) = delivery {
        sqlx::query("INSERT INTO event_deliveries(scope,delivery_id,target) VALUES(?,?,?) ON CONFLICT DO NOTHING")
            .bind(scope).bind(id).bind(&key).execute(&mut *tx).await?;
        let previous: String = sqlx::query_scalar(
            "SELECT target FROM event_deliveries WHERE scope=? AND delivery_id=?",
        )
        .bind(scope)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if key != previous {
            tx.rollback().await?;
            return Ok(false);
        }
    }
    tx.commit().await?;
    Ok(true)
}
