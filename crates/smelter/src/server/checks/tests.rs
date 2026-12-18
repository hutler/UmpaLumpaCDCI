use super::*;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    routing::{get, post},
};
use std::sync::{Arc, Mutex};

fn pr(head: &str) -> Target {
    Target::GitHub {
        repo: "team/game".into(),
        number: 42,
        base: "0".repeat(40),
        head: head.repeat(40),
        tree: "a".repeat(40),
        name: "ci/game".into(),
    }
}

fn shelf(version: u64) -> Target {
    Target::Lode {
        depot: "game".into(),
        base: 5,
        shelf: 17,
        version,
        name: "ci/game".into(),
    }
}

fn settings(provider: &str, api: &str) -> Result<Vec<Publisher>> {
    let dir = tempfile::tempdir()?;
    fs::write(
        dir.path().join("publishers.json"),
        json!([{
            "id":"ci", "provider":provider, "api":api,
            "token_file":"writer", "read_token_file":"reader"
        }])
        .to_string(),
    )?;
    fs::write(dir.path().join("reader"), "read-only")?;
    fs::write(dir.path().join("writer"), "checks-only")?;
    load(dir.path())
}

#[test]
fn rejects_unsafe_destinations_and_shared_credentials() -> Result<()> {
    for api in [
        "http://evil.test",
        "https://secret@host.test",
        "https://host.test?token=bad",
    ] {
        assert!(settings("lode", api).is_err());
    }
    assert!(pr("x").key().is_err());
    assert!(shelf(0).key().is_err());
    let dir = tempfile::tempdir()?;
    fs::write(
        dir.path().join("publishers.json"),
        json!([{
            "id":"ci", "provider":"lode", "api":"https://lode.test",
            "token_file":"writer", "read_token_file":"reader"
        }])
        .to_string(),
    )?;
    fs::write(dir.path().join("reader"), "checks-only\n")?;
    fs::write(dir.path().join("writer"), "checks-only")?;
    assert!(load(dir.path()).is_err());
    fs::write(dir.path().join("reader"), "read-only")?;
    for name in ["operator.token", "publisher.token", "ai.token"] {
        let path = dir.path().join(name);
        fs::write(&path, "read-only\n")?;
        assert!(load(dir.path()).is_err(), "reader reused {name}");
        fs::write(&path, "checks-only\n")?;
        assert!(load(dir.path()).is_err(), "writer reused {name}");
        fs::write(&path, format!("unique-{name}"))?;
        load(dir.path())?;
    }
    Ok(())
}

#[test]
fn results_belong_to_one_head_or_version_and_one_reporter() -> Result<()> {
    let a = pr("a");
    let b = pr("b");
    assert_ne!(a.key()?, b.key()?);
    let status = Report::new(&a, "https://api.github.com", "a", "success");
    assert!(
        status
            .post
            .ends_with(&format!("/repos/team/game/statuses/{}", "a".repeat(40)))
    );
    let mut response = status.body.clone();
    response["creator"] = json!({"id":12});
    assert_eq!(status.matches(&response, None), Some("12".into()));
    assert_eq!(status.matches(&response, Some("10")), None);
    let v2 = Report::new(&shelf(2), "https://lode.test", "a", "success");
    let v3 = Report::new(&shelf(3), "https://lode.test", "a", "success");
    assert_ne!(v2.get, v3.get);
    let mut response = v2.body.clone();
    response["reporter"] = json!({"kind":"agent","name":"ci"});
    assert!(v2.matches(&response, None).is_some());
    assert!(v3.matches(&response, None).is_none());
    assert!(
        Report::new(&shelf(2), "https://lode.test", "b", "success")
            .matches(&response, None)
            .is_none()
    );
    Ok(())
}

async fn database(publishers: &[Publisher]) -> Result<SqlitePool> {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;
    sqlx::raw_sql(
        "CREATE TABLE pipelines (pipeline_id TEXT PRIMARY KEY);
                   CREATE TABLE runs (pipeline_id TEXT, status TEXT, current INTEGER);",
    )
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!("../005_checks.sql"))
        .execute(&pool)
        .await?;
    register(&pool, publishers).await?;
    Ok(pool)
}

async fn submit(pool: &SqlitePool, id: &str, target: &Target) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO pipelines VALUES(?)")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO runs VALUES(?,'running',1),(?,'lost',0)")
        .bind(id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    enqueue(&mut tx, id, target, "ci").await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn rerun_supersedes_only_same_target_and_credential_rotation_fails_closed() -> Result<()> {
    let mut publishers = settings("lode", "https://lode.test")?;
    let pool = database(&publishers).await?;
    submit(&pool, "a", &shelf(2)).await?;
    submit(&pool, "b", &shelf(3)).await?;
    submit(&pool, "c", &shelf(2)).await?;
    assert!(submit(&pool, "d", &pr("a")).await.is_err());
    let phases: Vec<String> =
        sqlx::query_scalar("SELECT phase FROM check_outbox ORDER BY pipeline_id")
            .fetch_all(&pool)
            .await?;
    assert_eq!(phases, ["superseded", "queued", "queued"]);
    publishers[0].token_fingerprint = digest("replacement");
    register(&pool, &publishers).await?;
    let client = Client::new();
    assert!(tick(&pool, &publishers, &client).await?);
    let postponed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM check_outbox WHERE retry_at>0 AND sending IS NULL",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(postponed, 1);
    Ok(())
}

#[derive(Default)]
struct Remote {
    posts: Vec<Value>,
    reads: usize,
}

type Shared = Arc<Mutex<Remote>>;

// Simulate a proxy losing the response after the service accepted the POST.
async fn accept(
    State(remote): State<Shared>,
    uri: Uri,
    headers: HeaderMap,
    Json(mut body): Json<Value>,
) -> StatusCode {
    assert_eq!(headers["authorization"], "Bearer checks-only");
    match uri.path() {
        "/api/v1/depots/game/checks" => {
            assert_eq!(body["target"], json!({"kind":"shelf","id":17,"version":2}));
            body["reporter"] = json!({"name":"ci","kind":"agent"});
        }
        other => {
            assert_eq!(
                other,
                format!("/repos/team/game/statuses/{}", "a".repeat(40))
            );
            body["creator"] = json!({"id":23});
        }
    }
    remote.lock().unwrap().posts.push(body);
    StatusCode::BAD_GATEWAY
}

async fn read(State(remote): State<Shared>, uri: Uri, headers: HeaderMap) -> Json<Value> {
    assert_eq!(headers["authorization"], "Bearer read-only");
    let mut remote = remote.lock().unwrap();
    remote.reads += 1;
    let items = if remote.reads == 1 {
        vec![]
    } else {
        remote.posts.iter().rev().take(1).collect()
    };
    if uri.path() == "/api/v1/depots/game/checks" {
        assert_eq!(
            uri.query(),
            Some("target_kind=shelf&target_id=17&target_version=2")
        );
        Json(json!({"checks":items}))
    } else {
        assert_eq!(
            uri.path(),
            format!("/repos/team/game/commits/{}/statuses", "a".repeat(40))
        );
        Json(json!(items))
    }
}

#[tokio::test]
async fn response_loss_and_restart_reconcile_both_phases_without_duplicate_posts() -> Result<()> {
    for (provider, target) in [("github", pr("a")), ("lode", shelf(2))] {
        let remote = Shared::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let publishers = settings(provider, &format!("http://{}", listener.local_addr()?))?;
        let router = Router::new()
            .route("/{*path}", post(accept).merge(get(read)))
            .with_state(remote.clone());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let pool = database(&publishers).await?;
        submit(&pool, "test", &target).await?;
        let client = Client::builder().no_proxy().build()?;
        let step = || tick(&pool, &publishers, &client);
        assert!(step().await?); // POST pending: lost response
        register(&pool, &publishers).await?; // restart
        assert!(step().await?); // GET: not visible yet
        assert!(!step().await?);
        sqlx::query("UPDATE check_outbox SET retry_at=0")
            .execute(&pool)
            .await?;
        assert!(step().await?); // GET: pending
        assert!(!step().await?); // still running
        sqlx::query("UPDATE runs SET status='succeeded' WHERE current=1")
            .execute(&pool)
            .await?;
        assert!(step().await?); // POST success: lost response
        assert!(step().await?); // GET: success
        assert!(!step().await?);
        let phase: String = sqlx::query_scalar("SELECT phase FROM check_outbox")
            .fetch_one(&pool)
            .await?;
        assert_eq!(phase, "done");
        let remote = remote.lock().unwrap();
        assert_eq!(remote.reads, 3);
        assert_eq!(remote.posts.len(), 2);
        assert_eq!(remote.posts[0]["state"], "pending");
        assert_eq!(remote.posts[1]["state"], "success");
        task.abort();
    }
    Ok(())
}
