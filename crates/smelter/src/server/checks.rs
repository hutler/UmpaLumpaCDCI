//! Durable, single-writer status publication. The server owns the destination
//! and credentials. Neither the pipeline plan nor an agent can supply them.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, SqlitePool};

use super::store::digest;
#[cfg(test)]
mod tests;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Publisher {
    pub(super) id: String,
    pub(super) api: String,
    pub(super) provider: String,
    token_file: PathBuf,
    read_token_file: Option<PathBuf>,
    #[serde(skip)]
    pub(super) token_fingerprint: String,
    #[serde(skip)]
    writer: String,
    #[serde(skip)]
    reader: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "provider", rename_all = "lowercase")]
pub(super) enum Target {
    GitHub {
        repo: String,
        number: u64,
        base: String,
        head: String,
        tree: String,
        name: String,
    },
    Lode {
        depot: String,
        base: u64,
        shelf: u64,
        version: u64,
        name: String,
    },
}

fn token(dir: &Path, path: &Path) -> Result<String> {
    let value = fs::read_to_string(dir.join(path)).context("read publisher token file")?;
    let value = value.trim();
    ensure!(
        !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic()),
        "invalid publisher token"
    );
    Ok(value.to_owned())
}

pub(super) fn load(dir: &Path) -> Result<Vec<Publisher>> {
    let path = dir.join("publishers.json");
    if !path.try_exists()? {
        return Ok(vec![]);
    }
    let mut list: Vec<Publisher> = serde_json::from_slice(&fs::read(path)?)?;
    let mut seen = HashSet::new();
    let mut server_tokens = HashSet::new();
    server_tokens.extend(super::model_token_digest(dir)?);
    for path in super::ROLE_TOKENS {
        if dir.join(path).try_exists()? {
            server_tokens.insert(digest(&token(dir, Path::new(path))?));
        }
    }
    let mut reserved = server_tokens.clone();
    for p in &mut list {
        ensure!(
            !p.id.is_empty() && seen.insert(p.id.clone()),
            "empty or duplicate publisher id"
        );
        ensure!(
            matches!(p.provider.as_str(), "github" | "lode"),
            "unknown check provider"
        );
        p.api = p.api.trim_end_matches('/').to_owned();
        let url = Url::parse(&p.api)?;
        let local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
        ensure!(
            url.origin().ascii_serialization() == p.api
                && (url.scheme() == "https" || (url.scheme() == "http" && local))
                && (p.provider == "lode" || local || p.api == "https://api.github.com"),
            "expected HTTPS provider origin or loopback HTTP"
        );
        p.writer = token(dir, &p.token_file)?;
        p.reader = match &p.read_token_file {
            Some(path) => {
                let reader = token(dir, path)?;
                let fingerprint = digest(&reader);
                ensure!(!server_tokens.contains(&fingerprint), "reused server token");
                reserved.insert(fingerprint);
                reader
            }
            None => {
                ensure!(
                    p.provider == "github",
                    "Lode publisher requires a separate read_token_file"
                );
                p.writer.clone()
            }
        };
        p.token_fingerprint = digest(&p.writer);
    }
    ensure!(
        list.iter()
            .all(|p| !reserved.contains(&p.token_fingerprint)),
        "publisher token must differ from read and server tokens"
    );
    Ok(list)
}

fn component(value: &str) -> bool {
    !matches!(value, "" | "." | "..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
}

impl Target {
    // The provider replaces this exact external status on a manual rerun.
    fn key(&self) -> Result<(&'static str, String)> {
        let (provider, name, key) = match self {
            Self::GitHub {
                repo,
                number,
                base,
                head,
                tree,
                name,
            } => {
                let (owner, project) = repo.split_once('/').context("expected owner/repo")?;
                ensure!(
                    component(owner) && component(project) && *number > 0,
                    "invalid PR"
                );
                for sha in [base, head, tree] {
                    ensure!(
                        sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
                        "expected full GitHub SHA"
                    );
                }
                (
                    "github",
                    name,
                    format!("{repo}/{head}/{name}").to_ascii_lowercase(),
                )
            }
            Self::Lode {
                depot,
                base,
                shelf,
                version,
                name,
            } => {
                ensure!(
                    component(depot) && *base > 0 && *shelf > 0 && *version > 0,
                    "invalid shelf"
                );
                ("lode", name, format!("{depot}/{shelf}@{version}/{name}"))
            }
        };
        ensure!(
            (1..=100).contains(&name.len())
                && name.bytes().all(|b| b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || matches!(b, b'-' | b'/' | b'.' | b'_')),
            "invalid check name"
        );
        Ok((provider, key))
    }
}

pub(super) async fn enqueue(
    conn: &mut SqliteConnection,
    pipeline_id: &str,
    target: &Target,
    publisher_id: &str,
) -> Result<()> {
    let (provider, key) = target.key()?;
    let (api, fingerprint) = sqlx::query_as::<_, (String, String)>(
        "SELECT api,fingerprint FROM check_publishers WHERE id=? AND provider=?",
    )
    .bind(publisher_id)
    .bind(provider)
    .fetch_optional(&mut *conn)
    .await?
    .context("missing or incompatible publisher")?;
    let destination = serde_json::to_string(&(provider, &api, key))?;
    sqlx::query("UPDATE check_outbox SET phase='superseded' WHERE destination=? AND phase IN ('queued','pending')")
        .bind(&destination).execute(&mut *conn).await?;
    sqlx::query("INSERT INTO check_outbox (pipeline_id,publisher,fingerprint,api,target,destination) VALUES(?,?,?,?,?,?)")
        .bind(pipeline_id).bind(publisher_id).bind(fingerprint).bind(api)
        .bind(serde_json::to_string(target)?).bind(destination).execute(conn).await?;
    Ok(())
}

async fn register(pool: &SqlitePool, publishers: &[Publisher]) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM check_publishers")
        .execute(&mut *tx)
        .await?;
    for p in publishers {
        sqlx::query("INSERT INTO check_publishers(id,provider,api,fingerprint) VALUES(?,?,?,?)")
            .bind(&p.id)
            .bind(&p.provider)
            .bind(&p.api)
            .bind(&p.token_fingerprint)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub(super) async fn spawn(pool: SqlitePool, dir: &Path) -> Result<()> {
    let publishers = load(dir)?;
    register(&pool, &publishers).await?;
    if publishers.is_empty() {
        return Ok(());
    }
    let client = Client::builder()
        .user_agent(concat!("smelter/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()?;
    tokio::spawn(async move {
        loop {
            match tick(&pool, &publishers, &client).await {
                Ok(true) => continue,
                Ok(false) => (),
                Err(err) => eprintln!("check outbox error: {err}"),
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
    Ok(())
}

// The single server lock and one worker serialize publication even when two
// pipelines finish in reverse order. Never hold the SQL connection during HTTP.
async fn tick(pool: &SqlitePool, publishers: &[Publisher], client: &Client) -> Result<bool> {
    let Some(row) = sqlx::query(
        "SELECT o.*, CASE
           WHEN sending IS NOT NULL THEN sending
           WHEN phase='queued' THEN 'pending'
           WHEN count(r.status)=0 OR max(r.status IN ('queued','running','cancelling')) THEN NULL
           WHEN max(r.status='failed') THEN 'failure'
           WHEN max(r.status='lost') THEN 'error'
           WHEN max(r.status='cancelled') THEN 'cancelled'
           WHEN min(r.status='succeeded') THEN 'success'
           ELSE 'error' END AS desired
         FROM check_outbox o LEFT JOIN runs r ON r.pipeline_id=o.pipeline_id AND r.current=1
         WHERE phase IN ('queued','pending') AND retry_at<=unixepoch()
         GROUP BY o.pipeline_id HAVING desired IS NOT NULL ORDER BY o.rowid LIMIT 1",
    )
    .fetch_optional(pool)
    .await?
    else {
        return Ok(false);
    };

    let id: &str = row.try_get("pipeline_id")?;
    let target: Target = serde_json::from_str(row.try_get("target")?)?;
    let (provider, _) = target.key()?;
    let publisher: &str = row.try_get("publisher")?;
    let api: &str = row.try_get("api")?;
    let fingerprint: &str = row.try_get("fingerprint")?;
    let state: &str = row.try_get("desired")?;
    let reporter: Option<&str> = row.try_get("reporter")?;
    let recovering = row.try_get::<Option<&str>, _>("sending")?.is_some();

    let Some(p) = publishers.iter().find(|p| {
        p.id == publisher
            && p.provider == provider
            && p.api == api
            && p.token_fingerprint == fingerprint
    }) else {
        eprintln!("check {id}: pinned publisher unavailable, restore the original configuration");
        postpone(pool, id, !recovering).await?;
        return Ok(true);
    };
    let report = Report::new(&target, api, id, state);
    let response = if recovering {
        report.read(client, &p.reader, reporter).await
    } else {
        let eligible = sqlx::query("UPDATE check_outbox SET sending=? WHERE pipeline_id=? AND phase IN ('queued','pending') AND sending IS NULL")
            .bind(state).bind(id).execute(pool).await?;
        if eligible.rows_affected() == 0 {
            return Ok(true);
        }
        let sent = client
            .post(&report.post)
            .bearer_auth(&p.writer)
            .json(&report.body)
            .send()
            .await;
        match sent {
            Ok(r) if r.status().is_success() => r
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| report.matches(&v, reporter)),
            Ok(r)
                if r.status().is_client_error()
                    && r.status() != reqwest::StatusCode::REQUEST_TIMEOUT =>
            {
                eprintln!("check {id}: publisher rejected request ({})", r.status());
                postpone(pool, id, true).await?;
                return Ok(true);
            }
            Err(err) if err.is_connect() => {
                eprintln!("check {id}: could not connect");
                postpone(pool, id, true).await?;
                return Ok(true);
            }
            _ => None,
        }
    };

    if let Some(author) = response {
        let phase = if state == "pending" {
            "pending"
        } else {
            "done"
        };
        sqlx::query("UPDATE check_outbox SET phase=?,reporter=?,result=?,sending=NULL,retry_at=0 WHERE pipeline_id=? AND phase IN ('queued','pending')")
            .bind(phase).bind(author).bind(state).bind(id).execute(pool).await?;
    } else if recovering {
        eprintln!("check {id}: delivery unconfirmed, will reconcile again without reposting");
        postpone(pool, id, false).await?;
    }
    // A lost POST response is reconciled by GET on the next tick.
    Ok(true)
}

async fn postpone(pool: &SqlitePool, id: &str, can_resend: bool) -> Result<()> {
    sqlx::query("UPDATE check_outbox SET retry_at=unixepoch()+30, sending=CASE WHEN ? THEN NULL ELSE sending END WHERE pipeline_id=?")
        .bind(can_resend).bind(id).execute(pool).await?;
    Ok(())
}

// The marker distinguishes this attempt from an older result with the same
// state and check name. It contains no local path or repository credential.
struct Report {
    post: String,
    get: String,
    body: Value,
    github: bool,
}

impl Report {
    fn new(target: &Target, api: &str, id: &str, state: &str) -> Self {
        let marker = format!("Smelter {id} {state}");
        match target {
            Target::GitHub {
                repo, head, name, ..
            } => {
                let state = if state == "cancelled" { "error" } else { state };
                Self {
                    post: format!("{api}/repos/{repo}/statuses/{head}"),
                    get: format!("{api}/repos/{repo}/commits/{head}/statuses"),
                    body: json!({"state":state, "context":name, "description":marker}),
                    github: true,
                }
            }
            Target::Lode {
                depot,
                shelf,
                version,
                name,
                ..
            } => {
                let post = format!("{api}/api/v1/depots/{depot}/checks");
                Self {
                    get: format!(
                        "{post}?target_kind=shelf&target_id={shelf}&target_version={version}"
                    ),
                    post,
                    body: json!({"state":state, "name":name, "summary":marker,
                        "target":{"kind":"shelf","id":shelf,"version":version}}),
                    github: false,
                }
            }
        }
    }

    fn matches(&self, value: &Value, reporter: Option<&str>) -> Option<String> {
        if !self
            .body
            .as_object()?
            .iter()
            .all(|(k, v)| value.get(k) == Some(v))
        {
            return None;
        }
        let author = if self.github {
            value["creator"]["id"].as_u64()?.to_string()
        } else {
            value["reporter"]["name"].as_str()?;
            value["reporter"].to_string()
        };
        reporter.is_none_or(|old| old == author).then_some(author)
    }

    async fn read(&self, client: &Client, token: &str, reporter: Option<&str>) -> Option<String> {
        // GitHub lists newest first. Stop at this context, even when it
        // belongs to another run. Never use an older, shadowed success.
        for page in 1..=10 {
            let mut req = client.get(&self.get).bearer_auth(token);
            if self.github {
                req = req.query(&[("per_page", 100), ("page", page)]);
            }
            let response = req.send().await.ok()?;
            if !response.status().is_success() {
                return None;
            }
            let value: Value = response.json().await.ok()?;
            if !self.github {
                return value["checks"]
                    .as_array()?
                    .iter()
                    .find_map(|v| self.matches(v, reporter));
            }
            let statuses = value.as_array()?;
            if let Some(latest) = statuses.iter().find(|v| {
                v["context"].as_str().is_some_and(|s| {
                    s.eq_ignore_ascii_case(self.body["context"].as_str().unwrap_or_default())
                })
            }) {
                return self.matches(latest, reporter);
            }
            if statuses.len() < 100 {
                break;
            }
        }
        None
    }
}
