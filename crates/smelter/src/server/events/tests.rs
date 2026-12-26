use super::*;
use crate::server::App;
use crate::server::store::Store;
use axum::{Json, routing::get};
use serde_json::{Value, json};
use tokio::sync::watch;

async fn app(dir: &Path) -> Result<Shared> {
    let store = Store::open(dir).await?;
    sqlx::raw_sql(include_str!("../events.sql"))
        .execute(&store.pool)
        .await?;
    Ok(Arc::new(App {
        store,
        admin: digest("admin"),
        reader: digest("reader"),
        access: Default::default(),
        model: Default::default(),
        online: Default::default(),
        changes: watch::channel(()).0,
    }))
}

fn worker(config: Value) -> Result<Worker> {
    let config: Trigger = serde_json::from_value(config)?;
    Ok(Worker {
        scope: config.scope()?,
        config,
        client: reqwest::Client::builder().no_proxy().build()?,
        token: Some("read".into()),
        secret: Some("case sensitive secret".into()),
        wake: Notify::new(),
    })
}

fn headers(body: &[u8]) -> HeaderMap {
    let mut mac = Hmac::<Sha256>::new_from_slice(b"case sensitive secret").unwrap();
    mac.update(body);
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-lode-signature",
        format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
            .parse()
            .unwrap(),
    );
    headers.insert("x-lode-delivery", "123".parse().unwrap());
    headers
}

async fn serve(routes: Router) -> Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    Ok(format!("http://{addr}"))
}

#[tokio::test]
async fn signed_delivery_and_feed_share_targets_but_not_versions_or_pipelines() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let app = app(dir.path()).await?;
    let pool = &app.store.pool;
    let w = worker(
        json!({"id":"ci","kind":"lode_shelf","file":"x.yml","repository":"game","branch":"main"}),
    )?;
    let raw = br#"{ "event":"shelf.updated", "depot":"game","data":{"shelf_id":17,"base_rev":10,"version":2,"branch":"main"} }"#;
    let h = headers(raw);
    let value: Value = serde_json::from_slice(raw)?;
    let reformatted = serde_json::to_vec(&value)?;
    assert!(matches!(
        w.webhook(pool, &h, &reformatted).await,
        Err(Error(StatusCode::UNAUTHORIZED, _))
    ));
    for _ in 0..2 {
        assert!(matches!(
            w.webhook(pool, &h, raw).await,
            Ok(StatusCode::ACCEPTED)
        ));
    }
    let old = w.config.parse_event(&value)?.unwrap();
    assert!(enqueue(pool, &w.scope, &old, None).await?);
    assert!(enqueue(pool, &w.scope, &old, Some("456")).await?);
    let new = Target::Shelf {
        id: 17,
        version: 3,
        base: 10,
    };
    assert!(!enqueue(pool, &w.scope, &new, Some("123")).await?);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM event_targets")
            .fetch_one(pool)
            .await?,
        1
    );
    assert!(enqueue(pool, &w.scope, &new, None).await?);
    assert!(enqueue(pool, "other-pipeline", &old, Some("123")).await?);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM event_targets")
            .fetch_one(pool)
            .await?,
        3
    );
    Ok(())
}

#[tokio::test]
async fn lode_truncated_history_restart_and_transaction_rollback() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("pipeline.yml");
    let api = serve(
        Router::new()
            .route(
                "/api/v1/depots/game/events",
                get(|h: HeaderMap| async move {
                    assert_eq!(h["authorization"], "Bearer read");
                    Json(json!({"truncated":true,"next":42,"events":[
                        {"event":"revision.created","depot":"game","data":{"branch":"main","rev":2}}
                    ]}))
                }),
            )
            .route(
                "/api/v1/depots/game/revisions",
                get(|| async {
                    Json(json!({"revisions":[{"branch":"main","rev":1},{"branch":"main","rev":2}]}))
                }),
            )
            .route(
                "/api/v1/depots/game/revisions/{rev}",
                get(|Id(rev): Id<u64>| async move { Json(json!({"branch":"main","rev":rev})) }),
            ),
    )
    .await?;
    fs::write(
        &file,
        format!(
            "version: 1\nsources:\n- kind: lode\n  path: content\n  url: {api}/game\njobs:\n  build:\n    command: [test]\n"
        ),
    )?;
    let w = worker(
        json!({"id":"ci","kind":"lode_revision","file":file,"source":"content","repository":"game","branch":"main","api":api}),
    )?;
    {
        let server = app(dir.path()).await?;
        let pool = &server.store.pool;
        let next = w.poll(pool).await?;
        sqlx::query(
            "CREATE TEMP TRIGGER fail AFTER UPDATE ON event_targets
            BEGIN SELECT RAISE(FAIL,'simulate crash before commit'); END",
        )
        .execute(pool)
        .await?;
        assert!(w.drain(&server, next).await.is_err());
        assert!(server.store.pipelines().await?.is_empty());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM event_cursors")
                .fetch_one(pool)
                .await?,
            0
        );
        pool.close().await;
    }
    let server = app(dir.path()).await?;
    // Process the recovered inbox before being able to poll again.
    w.drain(&server, None).await?;
    assert_eq!(server.store.pipelines().await?.len(), 2);
    let next = w.poll(&server.store.pool).await?;
    w.drain(&server, next).await?;
    let plans = server.store.pipelines().await?;
    assert_eq!(plans.len(), 2);
    assert_eq!(plans[1].plan.sources[0].revision, "1");
    assert_eq!(plans[0].plan.sources[0].revision, "2");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT after_id FROM event_cursors")
            .fetch_one(&server.store.pool)
            .await?,
        42
    );
    // A deliberate operator retry uses a fresh ID without disturbing the inbox.
    server.store.submit(plans[0].plan.clone()).await?;
    assert_eq!(server.store.pipelines().await?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn github_pr_pins_live_head_and_tree_rejects_stale_and_queues_check_atomically() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let server = app(dir.path()).await?;
    let pool = &server.store.pool;
    let file = dir.path().join("pipeline.yml");
    fs::write(
        &file,
        "version: 1\nsources:\n- kind: git\n  path: code\n  url: https://github.com/acme/game.git\njobs:\n  test:\n    command: [test]\n",
    )?;
    let pr = json!({"number":10,"state":"open","head":{"sha":"a".repeat(40)},"base":{"sha":"b".repeat(40),"ref":"main"}});
    let current = pr.clone();
    let api = serve(
        Router::new()
            .route(
                "/repos/acme/game/pulls",
                get(move || async move { Json(json!([pr])) }),
            )
            .route(
                "/repos/acme/game/pulls/10",
                get(move || async move { Json(current) }),
            )
            .route(
                "/repos/acme/game/commits/{head}",
                get(|Id(head): Id<String>| async move {
                    Json(json!({"sha":head,"commit":{"tree":{"sha":"c".repeat(40)}}}))
                }),
            ),
    )
    .await?;
    let w = worker(
        json!({"id":"ci","kind":"github_pr","file":file,"source":"code","repository":"acme/game","branch":"main",
        "api":api,"publisher":"bot","check":"ci/test"}),
    )?;
    let old = Target::Pr {
        number: 10,
        base: "b".repeat(40),
        head: "d".repeat(40),
    };
    enqueue(pool, &w.scope, &old, Some("signed-event")).await?;
    w.poll(pool).await?;
    // Missing publisher must roll back both the queue and the target binding.
    assert!(w.drain(&server, None).await.is_err());
    assert!(server.store.pipelines().await?.is_empty());
    sqlx::query("INSERT INTO check_publishers VALUES('bot','github',?,'fingerprint')")
        .bind(api)
        .execute(pool)
        .await?;
    w.drain(&server, None).await?;
    let plans = server.store.pipelines().await?;
    assert_eq!(plans.len(), 1);
    let plan = &plans[0].plan;
    assert!(plan.isolated);
    let review = plan.sources[0].pr.as_ref().unwrap();
    assert_eq!(review.tree, "c".repeat(40));
    assert_eq!(review.head, "a".repeat(40));
    assert_eq!(review.base, "b".repeat(40));
    let target: String = sqlx::query_scalar("SELECT target FROM check_outbox WHERE pipeline_id=?")
        .bind(&plans[0].pipeline_id)
        .fetch_one(pool)
        .await?;
    assert_eq!(serde_json::from_str::<Value>(&target)?["tree"], review.tree);
    Ok(())
}

#[tokio::test]
async fn skipped_pr_can_return_but_published_target_is_never_reopened() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let server = app(dir.path()).await?;
    let pool = &server.store.pool;
    let target = Target::Pr {
        number: 10,
        head: "a".repeat(40),
        base: "b".repeat(40),
    };
    enqueue(pool, "scope", &target, Some("first")).await?;
    sqlx::query("UPDATE event_targets SET skipped=1")
        .execute(pool)
        .await?;
    enqueue(pool, "scope", &target, None).await?;
    let pending = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM event_targets WHERE skipped=0 AND pipeline_id IS NULL",
        )
        .fetch_one(pool)
    };
    assert_eq!(pending().await?, 1);
    sqlx::query("INSERT INTO pipelines(pipeline_id,plan,created_at) VALUES('p','{}',1)")
        .execute(pool)
        .await?;
    sqlx::query("UPDATE event_targets SET pipeline_id='p'")
        .execute(pool)
        .await?;
    enqueue(pool, "scope", &target, Some("second")).await?;
    assert_eq!(pending().await?, 0);
    server.store.pool.close().await;
    Ok(())
}

#[tokio::test]
async fn duplicate_report_destinations_are_rejected_across_projects() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let server = app(dir.path()).await?;
    fs::write(dir.path().join("write.token"), "dedicated-token")?;
    fs::write(dir.path().join("publishers.json"),json!([{"id":"ci","provider":"github","api":"https://api.github.com","token_file":"write.token"}]).to_string())?;
    let rule = |id: &str, repo: &str| {
        json!({"file":id, "kind":"github_pr","branch":"main",
       "source":"game","poll_secs":30,"repository":repo,"id":id,"check":"ci/test","publisher":"ci"})
    };
    fs::write(dir.path().join("a"), "")?;
    fs::write(dir.path().join("b"), "")?;
    fs::write(
        dir.path().join("events.json"),
        json!({"triggers":[rule("a","Acme/Test"),rule("b","acme/test")]}).to_string(),
    )?;
    let err = start(server.clone(), dir.path()).await.unwrap_err();
    assert!(err.to_string().contains("overwrite"));
    server.store.pool.close().await;
    Ok(())
}

#[tokio::test]
async fn schedule_is_idempotent_per_slot_and_server_owns_authorization() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let server = app(dir.path()).await?;
    let file = dir.path().join("local.yml");
    fs::write(&file, "version: 1\njobs:\n  test:\n    command: [test]\n")?;
    let mut w = worker(json!({"id":"ci","kind":"schedule","file":file,"every_secs":60}))?;
    w.config.validate(&[])?;
    for slot in [2, 2, 3] {
        enqueue(
            &server.store.pool,
            &w.scope,
            &Target::Schedule { slot },
            None,
        )
        .await?;
        w.drain(&server, None).await?;
    }
    assert_eq!(server.store.pipelines().await?.len(), 2);
    assert!(
        w.webhook(&server.store.pool, &HeaderMap::new(), b"{}")
            .await
            .is_err()
    );
    w.config.publisher = Some("bot".to_owned());
    assert!(w.config.validate(&[]).is_err());
    Ok(())
}
#[tokio::test]
async fn github_hook_route_authenticates_body_and_branch_before_submitting() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let server = app(dir.path()).await?;
    let file = dir.path().join("pipeline.yml");
    fs::write(
        &file,
        "version: 1\nsources:\n- kind: git\n  path: code\n  url: https://github.com/acme/game.git\njobs:\n  test:\n    command: [test]\n",
    )?;
    fs::write(dir.path().join("hook.secret"), "case sensitive secret")?;
    fs::write(dir.path().join("ai.token"), "model-credential-123\n")?;
    fs::write(dir.path().join("copy.token"), "model-credential-123")?;
    for field in ["read_token_file", "secret_file"] {
        let mut rule = json!({
            "kind":"github_push","source":"code","repository":"acme/game","branch":"main",
            "file":"pipeline.yml","id":"push","secret_file":"hook.secret"
        });
        rule[field] = json!("copy.token");
        fs::write(
            dir.path().join("events.json"),
            json!({"triggers":[rule]}).to_string(),
        )?;
        let err = start(server.clone(), dir.path()).await.unwrap_err();
        assert!(err.to_string().contains("reused event credential"));
    }
    fs::write(
        dir.path().join("events.json"),
        serde_json::to_string(&json!({"triggers":[{
            "kind":"github_push","source":"code","repository":"acme/game","branch":"main",
            "file":"pipeline.yml","id":"push","secret_file":"hook.secret"
        }]}))?,
    )?;
    let api = serve(
        start(server.clone(), dir.path())
            .await?
            .with_state(server.clone()),
    )
    .await?;
    let client = reqwest::Client::builder().no_proxy().build()?;
    let send = |branch: &str, valid: bool| {
        let body = json!({"repository":{"full_name":"acme/game"},"ref":format!("refs/heads/{branch}"),"after":"e".repeat(40)}).to_string();
        let h = headers(if valid { body.as_bytes() } else { b"wrong" });
        client
            .post(format!("{api}/hooks/push"))
            .header("x-github-delivery", "push-1")
            .header("x-hub-signature-256", &h["x-lode-signature"])
            .body(body)
            .send()
    };
    assert_eq!(send("main", false).await?.status(), 401);
    assert_eq!(send("other", true).await?.status(), 204);
    assert!(server.store.pipelines().await?.is_empty());
    assert_eq!(send("main", true).await?.status(), 202);
    assert_eq!(send("main", true).await?.status(), 202);
    tokio::time::timeout(Duration::from_secs(5), async {
        while server.store.pipelines().await.unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    let plans = server.store.pipelines().await?;
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0].plan.sources[0].revision, "e".repeat(40));
    // The test HTTP task is bound to this short-lived runtime.
    server.store.pool.close().await;
    Ok(())
}
