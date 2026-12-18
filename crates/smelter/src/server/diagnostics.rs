//! Build a deterministic local report from the immutable attempt and log.
//! The sole SQLite writer is released before scanning either file.
mod parser;
#[cfg(test)]
mod tests;

use super::Store;
use anyhow::Result;
use parser::Finding;
use serde::Serialize;
use serde_json::{Value, json};
use smelter_protocol::{Plan, Run};
use sqlx::Row;
use std::{
    collections::{BTreeSet, HashMap},
    fs::File,
    io::{BufRead, BufReader, ErrorKind, Read},
    path::Path,
};

const MAX_LOG: u64 = 64 * 1024 * 1024;
const MAX_LINE: u64 = 8192;
const MAX_LINES: u64 = 500_000;
const MAX_GROUPS: usize = 512;
const MAX_TESTS: usize = 1024;

#[derive(Default, Serialize)]
struct Metrics {
    log_bytes: u64,
    log_lines: u64,
    error_count: u64,
    warning_count: u64,
    tests_passed: u64,
    tests_failed: u64,
    tests_skipped: u64,
    artifact_bytes: i64,
    duration_ms: Option<i64>,
    queue_ms: Option<i64>,
}

#[derive(Serialize)]
struct Location {
    log_line: u64,
    offset: u64,
    log_url: String,
    web_url: String,
}

impl Location {
    fn new(run: &Run, log_line: u64, offset: u64) -> Self {
        let id = &run.run_id;
        Self {
            log_line,
            offset,
            log_url: format!("/api/v1/runs/{id}/log?offset={offset}"),
            web_url: format!("/runs/{id}?offset={offset}"),
        }
    }
}

#[derive(Serialize)]
struct Group {
    #[serde(flatten)]
    finding: Finding,
    #[serde(flatten)]
    location: Location,
    count: u64,
    is_new: Option<bool>,
}

#[derive(Serialize)]
struct Test {
    name: String,
    status: &'static str,
    #[serde(flatten)]
    location: Location,
}

#[derive(Default)]
struct Scan {
    metrics: Metrics,
    groups: Vec<Group>,
    seen: HashMap<Finding, usize>,
    tests: Vec<Test>,
    truncated: bool,
    missing: bool,
}

impl Scan {
    fn record(&mut self, run: &Run, offset: u64, raw: &str) {
        let location = || Location::new(run, self.metrics.log_lines, offset);
        let clean = parser::clean(raw);
        if let Some((name, status)) = parser::test_result(&clean) {
            match status {
                "passed" => self.metrics.tests_passed += 1,
                "skipped" => self.metrics.tests_skipped += 1,
                _ => self.metrics.tests_failed += 1,
            }
            if self.tests.len() < MAX_TESTS {
                self.tests.push(Test {
                    name: name.to_owned(),
                    status,
                    location: location(),
                });
            } else {
                self.truncated = true;
            }
        }
        let Some(finding) = parser::diagnostic(&clean, run.attempt_id.as_deref()) else {
            return;
        };
        if finding.severity == "warning" {
            self.metrics.warning_count += 1;
        } else {
            self.metrics.error_count += 1;
        }
        if let Some(index) = self.seen.get(&finding) {
            self.groups[*index].count += 1;
        } else if self.groups.len() < MAX_GROUPS {
            self.seen.insert(finding.clone(), self.groups.len());
            self.groups.push(Group {
                finding,
                location: location(),
                count: 1,
                is_new: None,
            });
        } else {
            self.truncated = true;
        }
    }
}

fn scan(path: &Path, run: &Run) -> Result<Scan> {
    let mut result = Scan::default();
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            result.missing = run.attempt_id.is_some();
            return Ok(result);
        }
        Err(e) => return Err(e.into()),
    };
    let size = file.metadata()?.len();
    result.metrics.log_bytes = size;
    result.truncated = size > MAX_LOG;
    let limit = size.min(MAX_LOG);
    let mut reader = BufReader::new(file.take(limit));
    let mut line = Vec::new();
    let mut offset = 0;
    while offset < limit {
        if result.metrics.log_lines == MAX_LINES {
            result.truncated = true;
            break;
        }
        line.clear();
        // Keep offsets in original bytes, before stripping ANSI and CRLF.
        let n = reader
            .by_ref()
            .take(MAX_LINE)
            .read_until(b'\n', &mut line)? as u64;
        if n == 0 {
            result.truncated = true;
            break;
        }
        if !line.ends_with(b"\n") && offset + n < size {
            offset += n + reader.skip_until(b'\n')? as u64;
            result.metrics.log_lines += 1;
            result.truncated = true;
            continue;
        }
        result.metrics.log_lines += 1;
        result.record(run, offset, &String::from_utf8_lossy(&line));
        offset += n;
    }
    Ok(result)
}

async fn baseline(store: &Store, run: &Run) -> Result<Option<Run>> {
    let id = if let (Some(pipeline), Some(name)) = (&run.pipeline_id, &run.name) {
        sqlx::query_scalar::<_, String>(
            "SELECT r.run_id FROM diagnostic_history now
             JOIN pipelines p ON p.pipeline_id=now.pipeline_id
             JOIN diagnostic_history old ON old.scope=now.scope
             JOIN pipelines prev ON prev.pipeline_id=old.pipeline_id
             JOIN green g ON g.pipeline_id=old.pipeline_id
             JOIN runs r ON r.pipeline_id=old.pipeline_id
             WHERE now.pipeline_id=? AND r.name=? AND r.current=1 AND r.status='succeeded'
               AND (g.seq<=now.green_limit OR (now.green_limit IS NULL AND prev.rowid<p.rowid))
             ORDER BY g.seq DESC LIMIT 1",
        )
        .bind(pipeline)
        .bind(name)
        .fetch_optional(&store.pool)
        .await?
    } else {
        sqlx::query_scalar::<_, String>(
            "SELECT raw_baseline FROM diagnostic_attempts
            WHERE run_id=? AND raw_baseline IS NOT NULL",
        )
        .bind(&run.run_id)
        .fetch_optional(&store.pool)
        .await?
    };
    match id {
        Some(id) => store.get(&id).await,
        None => Ok(None),
    }
}

async fn plan(store: &Store, run: &Run) -> Result<Option<Plan>> {
    let Some(id) = &run.pipeline_id else {
        return Ok(None);
    };
    let data: String = sqlx::query_scalar("SELECT plan FROM pipelines WHERE pipeline_id=?")
        .bind(id)
        .fetch_one(&store.pool)
        .await?;
    Ok(Some(serde_json::from_str(&data)?))
}

// Expose snapshot deltas without fetching a repository or exposing patch text.
fn changes(before: Option<&Plan>, after: Option<&Plan>) -> Vec<Value> {
    let mut items = Vec::new();
    let Some(after) = after else { return items };
    let old = before.map(|p| p.sources.as_slice()).unwrap_or_default();
    let paths: BTreeSet<_> = old.iter().chain(&after.sources).map(|s| &s.path).collect();
    for path in paths {
        let a = old.iter().find(|s| s.path == *path);
        let b = after.sources.iter().find(|s| s.path == *path);
        if a == b {
            continue;
        }
        items.push(json!({
            "kind": b.or(a).map(|s|&s.kind),
            "path":path,
            "from":a.map(|s|&s.revision),"to":b.map(|s|&s.revision),
            "from_branch":a.map(|s|&s.branch),"to_branch":b.map(|s|&s.branch),
            "from_shelf":a.and_then(|s|s.shelf.as_ref()),"to_shelf":b.and_then(|s|s.shelf.as_ref()),
            "from_pr":a.and_then(|s|s.pr.as_ref()),"to_pr":b.and_then(|s|s.pr.as_ref()),
            "repository_changed":a.zip(b).is_some_and(|(x,y)|x.url!=y.url || x.kind!=y.kind),
            "patches_changed":a.zip(b).is_some_and(|(x,y)|x.patches!=y.patches),
        }));
    }
    let old_engine = before.and_then(|p| p.engine.as_ref());
    let new_engine = after.engine.as_ref();
    if old_engine != new_engine {
        items.push(
            json!({"kind":"engine","path":new_engine.or(old_engine).map(|e|&e.path),
            "from":old_engine.map(|e|&e.sha256),"to":new_engine.map(|e|&e.sha256)}),
        );
    }
    items
}

pub(super) async fn report(store: &Store, id: &str) -> Result<Option<Value>> {
    // Bound the concurrent CPU/memory cost of hostile logs, even if a caller
    // disconnects while a blocking read is in progress.
    static SCANS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let permit = SCANS.acquire().await?;
    let Some(run) = store.get(id).await? else {
        return Ok(None);
    };
    let prior = baseline(store, &run).await?;
    let old = match &prior {
        Some(r) => plan(store, r).await?,
        None => None,
    };
    let current = plan(store, &run).await?;
    let changes = changes(old.as_ref(), current.as_ref());
    let row = sqlx::query(
        "SELECT a.started_at,a.finished_at,
            (SELECT coalesce(sum(size),0) FROM artifacts
             WHERE run_id=r.run_id AND attempt_id=r.attempt_id) AS bytes
         FROM runs r LEFT JOIN diagnostic_attempts a USING(run_id) WHERE r.run_id=?",
    )
    .bind(id)
    .fetch_one(&store.pool)
    .await?;
    let start: Option<i64> = row.try_get("started_at")?;
    let end: Option<i64> = row.try_get("finished_at")?;
    let bytes: i64 = row.try_get("bytes")?;
    let log = store.log_path(id);
    let previous = prior.as_ref().map(|r| store.log_path(&r.run_id));
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut current = scan(&log, &run)?;
        let mut baseline_truncated = false;
        if let (Some(base), Some(file)) = (&prior, previous) {
            let last = scan(&file, base)?;
            baseline_truncated = last.truncated || last.missing;
            for group in &mut current.groups {
                group.is_new = if last.seen.contains_key(&group.finding) {
                    Some(false)
                } else if baseline_truncated {
                    None
                } else {
                    Some(true)
                };
            }
        }
        current.metrics.artifact_bytes = bytes;
        current.metrics.queue_ms = start.map(|t| (t - run.created_at).max(0));
        current.metrics.duration_ms = start.zip(end).map(|(a, b)| (b - a).max(0));
        Ok(Some(json!({
            "run_id":run.run_id,"status":run.status,"exit_code":run.exit_code,
            "baseline_run_id":prior.map(|r|r.run_id),"baseline_truncated":baseline_truncated,
            "errors":current.groups,"tests":current.tests,"changes":changes,
            "metrics":current.metrics,"truncated":current.truncated,"log_missing":current.missing
        })))
    })
    .await?
}
