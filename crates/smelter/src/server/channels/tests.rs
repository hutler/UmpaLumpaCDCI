use super::super::{Access, App};
use super::*;
use smelter_protocol::{Capabilities, Job, Plan, Run};
use std::path::Path;

pub(in crate::server) async fn server(dir: &Path) -> Shared {
    std::fs::write(dir.join("game.yml"), "").unwrap();
    std::fs::write(dir.join("other.yml"), "").unwrap();
    std::fs::write(
        dir.join("projects.json"),
        r#"{"projects":[{"name":"tide","file":"game.yml"},{"name":"other","file":"other.yml"}]}"#,
    )
    .unwrap();
    let store = Store::open(dir).await.unwrap();
    std::fs::create_dir_all(artifacts::directory(&store)).unwrap();
    App {
        store,
        admin: digest("admin"),
        reader: digest("reader"),
        model: Default::default(),
        access: Access::load(dir, "admin", "reader").unwrap(),
        online: Default::default(),
        changes: tokio::sync::watch::channel(()).0,
    }
    .into()
}

// Use the real M4 validator, including its report seal and attempt identity.
async fn staged(store: &Store, bytes: &str) -> anyhow::Result<Run> {
    staged_project(store, bytes, "tide").await
}

async fn staged_project(store: &Store, bytes: &str, project: &str) -> anyhow::Result<Run> {
    let agent = store
        .register(&store.issue().await?.token)
        .await?
        .unwrap()
        .agent_id;
    store.report(&agent, Some(&Capabilities::default())).await?;
    let events = [
        json!({"event":"build","version":1,"package":"game.bin","sha256":digest(bytes),
              "engine":"demo","compiler":"clang","sdk":"sdk","os":"linux","cpu":"zen","gpu":"RTX","driver":"621"}),
        json!({"event":"scene","camera":"fixed","scene":"intro","time_ms":1000,"seed":42,"settings":"high","warmup":5}),
        json!({"event":"frame","ms":1.0}),
        json!({"event":"result","status":"passed"}),
    ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
    let files = [
        ("game.bin", bytes),
        ("game.jsonl", events.as_str()),
        ("junit.xml", "<testsuite><testcase name='ok'/></testsuite>"),
    ];
    let job = Job {
        command: vec!["test".into()],
        artifacts: files.iter().map(|(path, _)| path.to_string()).collect(),
        timeout_secs: 30,
        ..Default::default()
    };
    let plan = Plan {
        version: 1,
        config_hash: "test".into(),
        jobs: [("game".into(), job)].into(),
        ..Default::default()
    };
    let mut tx = store.pool.begin().await?;
    store
        .submit_project(&mut tx, plan, Some(project), true)
        .await?;
    tx.commit().await?;
    let run = store.assign(&agent).await?.unwrap();
    for (name, data) in files {
        let hash = digest(data);
        std::fs::write(artifacts::directory(store).join(&hash), data)?;
        sqlx::query("INSERT INTO artifacts VALUES(?,?,?,?,?,?)")
            .bind(&run.run_id)
            .bind(&run.job_id)
            .bind(&run.attempt_id)
            .bind(name)
            .bind(hash)
            .bind(data.len() as i64)
            .execute(&store.pool)
            .await?;
    }
    assert_eq!(artifacts::assess(store, &run.run_id, true).await?, None);
    Ok(run)
}

async fn green(app: &Shared, bytes: &str) -> Entry {
    let run = staged(&app.store, bytes).await.unwrap();
    app.store
        .finish(run.attempt_id.as_deref().unwrap(), Some(0), None)
        .await
        .unwrap();
    let entry = lookup(&app.store, &run.run_id).await.unwrap();
    assert!(entry.active && entry.available);
    assert_eq!(entry.channel, "latest-green");
    assert_eq!(entry.attempt_id, run.attempt_id.unwrap());
    assert_eq!(entry.sha256, digest(bytes));
    entry
}

fn assign(source: &Entry, expected: Option<&Entry>) -> Change {
    Change {
        project: "tide".into(),
        channel: "qa".into(),
        action: "assign".into(),
        run_id: Some(source.run_id.clone()),
        sha256: Some(source.sha256.clone()),
        target_id: None,
        expected_id: expected.map(|e| e.id.clone()),
        request_id: Uuid::new_v4().to_string(),
        confirm: true,
    }
}

// Generate an actual schema-9 installation before the bridge ever opens it.
#[tokio::test]
#[ignore = "requires an empty, disposable SMELTER_SEED directory"]
async fn psina_seed() -> anyhow::Result<()> {
    let path = std::env::var_os("SMELTER_SEED").unwrap();
    let dir = Path::new(&path);
    assert!(dir.read_dir()?.next().is_none());
    crate::server::init(dir, "localhost")?;
    let app = server(dir).await;
    for file in ["game.yml", "other.yml"] {
        std::fs::write(
            dir.join(file),
            "version: 1\njobs:\n  build:\n    command: [node, --version]\n    timeout_secs: 30\n",
        )?;
    }
    let store = &app.store;
    for (name, project, channel) in [
        ("tide-one", "tide", "qa"),
        ("tide-two", "tide", "release-candidate"),
        ("classified", "other", "qa"),
        ("orphan", "unregistered", "qa"),
    ] {
        let run = staged_project(store, name, project).await?;
        std::fs::write(
            store.log_path(&run.run_id),
            format!("{name}\n").repeat(2048),
        )?;
        store
            .finish(run.attempt_id.as_deref().unwrap(), Some(0), None)
            .await?;
        if project != "unregistered" {
            let source = lookup(store, &run.run_id).await.unwrap();
            let mut cmd = assign(&source, None);
            cmd.project = project.into();
            cmd.channel = channel.into();
            publish(&app, cmd).await.unwrap();
        }
    }
    // Exercise the real first UBA submission, never fake user_version.
    let accelerated = std::env::var("SMELTER_SEED_FLOOR").as_deref() == Ok("10");
    if accelerated {
        use smelter_protocol::{AcceleratorMode, AcceleratorSpec, Source};
        let build = Job {
            command: [
                "ubt",
                "Probe",
                "Win64",
                "Development",
                "-Project=src/Probe.uproject",
            ]
            .map(String::from)
            .to_vec(),
            accelerator: Some(AcceleratorSpec {
                provider: "uba".into(),
                profile: "qa".into(),
                mode: AcceleratorMode::Required,
                pin: None,
            }),
            timeout_secs: 30,
            ..Default::default()
        };
        let pipeline = store
            .submit(Plan {
                version: 1,
                config_hash: "uba".into(),
                jobs: [("build".into(), build)].into(),
                sources: vec![Source {
                    kind: "git".into(),
                    url: "https://example.org/ue".into(),
                    path: "src".into(),
                    branch: "main".into(),
                    ..Default::default()
                }],
                ..Default::default()
            })
            .await?;
        store.cancel(&pipeline.runs[0].run_id).await?.unwrap();
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA user_version")
            .fetch_one(&store.pool)
            .await?,
        if accelerated { 10 } else { 9 }
    );
    Ok(())
}

async fn publish(app: &Shared, cmd: Change) -> Result<Entry, Error> {
    Ok(
        change(State(app.clone()), Extension(Role::Publisher), Json(cmd))
            .await?
            .0,
    )
}

pub(in crate::server) async fn assign_qa(app: &Shared, bytes: &str) -> String {
    let source = green(app, bytes).await;
    let expected = sqlx::query(
        "SELECT * FROM channel_history WHERE project='tide' AND channel='qa' AND active=1",
    )
    .fetch_optional(&app.store.readers)
    .await
    .unwrap()
    .map(Entry::read)
    .transpose()
    .unwrap();
    publish(app, assign(&source, expected.as_ref()))
        .await
        .unwrap()
        .id
}

async fn clean(app: &Shared) -> Value {
    cleanup(
        State(app.clone()),
        Extension(Role::Admin),
        Json(Cleanup {
            project: "tide".into(),
            confirm: true,
        }),
    )
    .await
    .unwrap()
    .0
}

#[tokio::test]
async fn requires_trusted_project_verified_report_and_all_jobs_green() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let app = server(dir.path()).await;
    let store = &app.store;
    let assert_rejected = async |id: String, bytes: &str| {
        assert_eq!(lookup(store, &id).await.unwrap_err().0, MISSING.0);
        let cmd = Change {
            project: "tide".into(),
            channel: "qa".into(),
            action: "assign".into(),
            run_id: Some(id),
            sha256: Some(digest(bytes)),
            target_id: None,
            expected_id: None,
            request_id: Uuid::new_v4().to_string(),
            confirm: true,
        };
        assert_eq!(publish(&app, cmd).await.unwrap_err().0, INVALID.0);
    };
    let failed = staged(store, "failed").await?;
    store
        .finish(failed.attempt_id.as_deref().unwrap(), Some(1), None)
        .await?;
    assert_rejected(failed.run_id, "failed").await;
    for plan in [
        json!({"isolated":true}),
        json!({"sources":[{"pr":{"number":4}}]}),
        json!({"sources":[{"shelf":{"id":2}}]}),
    ] {
        let run = staged(store, "review").await?;
        sqlx::query("UPDATE pipelines SET plan=? WHERE pipeline_id=?")
            .bind(plan.to_string())
            .bind(run.pipeline_id)
            .execute(&store.pool)
            .await?;
        store
            .finish(run.attempt_id.as_deref().unwrap(), Some(0), None)
            .await?;
        assert_rejected(run.run_id, "review").await;
    }
    for statement in [
        "UPDATE pipelines SET project=NULL WHERE pipeline_id=?",
        "INSERT INTO runs (run_id,job_id,command,created_at,status,pipeline_id,name) VALUES ('failed','failed','[]',0,'failed',?,'lint')",
        "DELETE FROM game_reports WHERE run_id IN (SELECT run_id FROM runs WHERE pipeline_id=?)",
        "UPDATE game_reports SET report=json_set(report,'$.verdict','failed') WHERE run_id IN (SELECT run_id FROM runs WHERE pipeline_id=?)",
        "UPDATE artifacts SET sha256='wrong' WHERE path='game.bin' AND run_id IN (SELECT run_id FROM runs WHERE pipeline_id=?)",
    ] {
        let run = staged(store, "blocked").await?;
        sqlx::query(statement)
            .bind(run.pipeline_id)
            .execute(&store.pool)
            .await?;
        store
            .finish(run.attempt_id.as_deref().unwrap(), Some(0), None)
            .await?;
        assert_rejected(run.run_id, "blocked").await;
    }
    let entry = green(&app, "clean").await;
    assert!(entry.previous_id.is_none());
    let cmd = assign(&entry, None);
    for role in [Role::Reader, Role::Operator] {
        assert_eq!(
            change(State(app.clone()), Extension(role), Json(cmd.clone()))
                .await
                .unwrap_err()
                .0,
            FORBIDDEN.0
        );
    }
    for bad in [
        Change {
            confirm: false,
            ..cmd.clone()
        },
        Change {
            project: "other".into(),
            ..cmd.clone()
        },
        Change {
            channel: "latest-green".into(),
            ..cmd.clone()
        },
        Change {
            sha256: Some(digest("different")),
            ..cmd.clone()
        },
    ] {
        assert!(publish(&app, bad).await.is_err());
    }
    std::fs::write(artifacts::directory(store).join(&entry.sha256), "wrong")?;
    assert_eq!(publish(&app, cmd).await.unwrap_err().0, CORRUPT.0);
    assert_eq!(
        detail(State(app.clone()), Id(entry.id.clone()))
            .await
            .unwrap_err()
            .0,
        CORRUPT.0
    );
    assert_eq!(
        download(State(app), Id(entry.id)).await.unwrap_err().0,
        CORRUPT.0
    );
    Ok(())
}

#[tokio::test]
async fn reader_downloads_the_selected_assignment_but_cannot_publish() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let app = server(dir.path()).await;
    let game = green(&app, "verified").await;
    let cmd = assign(&game, None);
    let publisher = std::fs::read_to_string(dir.path().join("publisher.token"))?;
    let routes = routes()
        .route_layer(axum::middleware::from_fn_with_state(
            app.clone(),
            super::super::authorize,
        ))
        .with_state(app.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let root = format!("http://{}/channels", listener.local_addr()?);
    let task = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build()?;
    let denied = client
        .post(&root)
        .bearer_auth("reader")
        .json(&cmd)
        .send()
        .await?;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let assigned: Value = client
        .post(&root)
        .bearer_auth(&publisher)
        .json(&cmd)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let active: Vec<Value> = client
        .get(format!("{root}?project=tide&channel=qa&active=true"))
        .bearer_auth("reader")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(active.as_slice(), std::slice::from_ref(&assigned));
    let url = format!("{root}/{}", assigned["id"].as_str().unwrap());
    let detail: Value = client
        .get(&url)
        .bearer_auth("reader")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(detail, assigned);
    let response = client
        .get(format!("{url}/download"))
        .bearer_auth("reader")
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(response.headers()["x-smelter-sha256"], game.sha256);
    assert_eq!(response.bytes().await?, "verified");
    let denied = client
        .post(format!("{root}/cleanup"))
        .bearer_auth(publisher)
        .json(&json!({"project":"tide","confirm":true}))
        .send()
        .await?;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    task.abort();
    let _ = task.await;
    app.store.pool.close().await;
    Ok(())
}

#[tokio::test]
async fn duplicate_and_competing_promotions_are_serialized() {
    let dir = tempfile::tempdir().unwrap();
    let app = server(dir.path()).await;
    let first = green(&app, "first").await;
    let a = assign(&first, None);
    let (left, right) = tokio::join!(publish(&app, a.clone()), publish(&app, a.clone()));
    let initial = left.unwrap();
    assert_eq!(initial.id, right.unwrap().id);
    assert_eq!(
        publish(
            &app,
            Change {
                channel: "development".into(),
                ..a.clone()
            }
        )
        .await
        .unwrap_err()
        .0,
        REUSED.0
    );
    let next = green(&app, "next").await;
    assert_eq!(next.previous_id.as_ref(), Some(&first.id));
    let other = green(&app, "other").await;
    let (left, right) = tokio::join!(
        publish(&app, assign(&next, Some(&initial))),
        publish(&app, assign(&other, Some(&initial)))
    );
    let (winner, loser) = if left.is_ok() {
        (left, right)
    } else {
        (right, left)
    };
    assert_eq!(loser.unwrap_err().0, CHANGED.0);
    assert_eq!(winner.unwrap().previous_id.as_ref(), Some(&initial.id));
    let replay = publish(&app, a).await.unwrap();
    assert_eq!(initial.id, replay.id);
    assert!(!replay.active);
    let response = download(State(app), Id(initial.id)).await.unwrap();
    assert_eq!(response.headers()["x-smelter-sha256"], first.sha256);
    assert_eq!(
        axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap(),
        "first"
    );
}

#[tokio::test]
async fn cleanup_racing_assignment_and_clear_preserves_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let app = server(dir.path()).await;
    let old = green(&app, "old").await;
    let qa = publish(&app, assign(&old, None)).await.unwrap();
    let shared = green(&app, "shared").await;
    let doomed = green(&app, "doomed").await;
    let engine = green(&app, "engine").await;
    let next = green(&app, "next").await;
    green(&app, "shared").await;
    let head = green(&app, "head").await;
    sqlx::query("UPDATE pipelines SET plan=json_set(plan,'$.engine.run_id',?) WHERE pipeline_id=?")
        .bind(&engine.run_id)
        .bind(&head.pipeline_id)
        .execute(&app.store.pool)
        .await
        .unwrap();
    let (result, removed) = tokio::join!(publish(&app, assign(&next, Some(&qa))), clean(&app));
    let current = match result {
        Ok(record) => {
            assert_eq!(removed, json!({"retired":2,"deleted":1}));
            record
        }
        Err(e) => {
            assert_eq!(e.0, GONE.0);
            assert_eq!(removed, json!({"retired":3,"deleted":2}));
            publish(&app, assign(&head, Some(&qa))).await.unwrap()
        }
    };
    assert!(open(&app, &current.id).await.unwrap().0.active);
    assert!(open(&app, &head.id).await.unwrap().0.active);
    assert!(open(&app, &engine.id).await.unwrap().0.available);
    let expired = publish(&app, assign(&doomed, Some(&current)))
        .await
        .unwrap_err();
    assert_eq!(expired.0, GONE.0);
    assert_eq!(
        detail(State(app.clone()), Id(shared.id))
            .await
            .unwrap_err()
            .0,
        GONE.0
    );
    assert!(
        artifacts::directory(&app.store)
            .join(&shared.sha256)
            .exists()
    );
    assert!(
        !artifacts::directory(&app.store)
            .join(&doomed.sha256)
            .exists()
    );
    let clear = Change {
        action: "clear".into(),
        run_id: None,
        sha256: None,
        ..assign(&old, Some(&current))
    };
    let (cleared, removed) = tokio::join!(publish(&app, clear), clean(&app));
    assert_eq!(removed, json!({"retired":0,"deleted":0}));
    let cleared = cleared.unwrap();
    assert!(!cleared.active && !cleared.available);
    assert_eq!(cleared.previous_id, Some(current.id));
    let rollback = Change {
        action: "rollback".into(),
        run_id: None,
        sha256: None,
        target_id: Some(qa.id),
        ..assign(&old, None)
    };
    for bad in [cleared.id, head.id] {
        assert_eq!(
            publish(
                &app,
                Change {
                    target_id: Some(bad),
                    ..rollback.clone()
                }
            )
            .await
            .unwrap_err()
            .0,
            INVALID.0
        );
    }
    let restored = publish(&app, rollback).await.unwrap();
    assert!(restored.active);
    assert_eq!(restored.sha256, old.sha256);
    assert_eq!(restored.attempt_id, old.attempt_id);
}

#[tokio::test]
async fn bounded_history_keeps_heads_and_pinned_builds_across_changes() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let app = server(dir.path()).await;
    let a = green(&app, "old").await;
    let original = publish(&app, assign(&a, None)).await.unwrap();
    let b = green(&app, "other").await;
    let mut current = publish(&app, assign(&b, Some(&original))).await.unwrap();
    for i in 0..50 {
        let next = if i % 2 == 0 { &a } else { &b };
        current = publish(&app, assign(next, Some(&current))).await.unwrap();
    }
    let retired = green(&app, "unreferenced").await;
    green(&app, "recent").await;
    let latest = green(&app, "newest").await;
    let view = |before: Option<String>, green_before: Option<String>| {
        snapshot(
            &app,
            Filter {
                project: Some("tide".into()),
                channel: Some("qa".into()),
                limit: Some(2),
                snapshot: true,
                before,
                green_before,
                active: None,
            },
        )
    };
    let first = view(None, None).await.unwrap().0;
    assert_eq!(first["history"]["items"][0]["id"], current.id);
    let cursor = |v: &Value| v["next"].as_str().map(str::to_owned);
    let next = cursor(&first["history"]);
    let older = cursor(&first["green"]);
    let newer = publish(&app, assign(&a, Some(&current))).await.unwrap();
    let (page, removed) = tokio::join!(view(next.clone(), older.clone()), clean(&app));
    assert_eq!(removed["retired"], 1);
    let raced = page.unwrap().0;
    let second = view(next, older).await.unwrap().0;
    assert_eq!(raced["history"], second["history"]);
    assert_eq!(second["heads"].as_array().unwrap().len(), 2);
    assert!(
        second["heads"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == newer.id)
    );
    assert!(
        second["heads"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == latest.id)
    );
    assert_eq!(
        second["history"]["items"][0]["id"],
        first["history"]["items"][1]["previous_id"]
    );
    assert_eq!(second["green"]["items"][1]["id"], a.id);
    assert!(!lookup(&app.store, &retired.id).await.unwrap().available);
    let mut items = second["history"].clone();
    let mut seen = 4;
    while let Some(c) = cursor(&items) {
        items = view(Some(c), None).await.unwrap().0["history"].take();
        seen += items["items"].as_array().unwrap().len();
        assert!(seen <= 52);
    }
    assert_eq!(seen, 52);
    assert_eq!(items["items"][1]["id"], original.id);
    let restore = Change {
        action: "rollback".into(),
        run_id: None,
        sha256: None,
        target_id: Some(original.id),
        ..assign(&a, Some(&newer))
    };
    let restored = publish(&app, restore.clone()).await.unwrap();
    assert_eq!(restored.sha256, a.sha256);
    assert_eq!(publish(&app, restore).await.unwrap().id, restored.id);
    Ok(())
}

#[tokio::test]
async fn upgrade_indexes_existing_games_once_in_completion_order() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let app = server(dir.path()).await;
    let first = staged(&app.store, "submitted first").await?;
    let second = green(&app, "finished first").await;
    app.store
        .finish(first.attempt_id.as_deref().unwrap(), Some(0), None)
        .await?;
    sqlx::raw_sql(
        "DROP TRIGGER automatic_channel; DROP TRIGGER advance_channel;
         DROP VIEW channel_history; DROP VIEW deliverable;
         DROP TABLE channel_heads; DROP TABLE channel_events; DROP TABLE channel_gc;
         DROP INDEX artifact_hash; PRAGMA user_version=8;",
    )
    .execute(&app.store.pool)
    .await?;
    app.store.pool.close().await;
    for _ in 0..2 {
        let upgraded = server(dir.path()).await;
        let response = list(
            State(upgraded.clone()),
            Query(Filter {
                project: Some("tide".into()),
                ..Filter::default()
            }),
        )
        .await
        .unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), 100_000).await?;
        let entries: Vec<Value> = serde_json::from_slice(&bytes)?;
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["active"], true);
        assert_eq!(entries[1]["active"], false);
        assert_eq!(entries[0]["run_id"], first.run_id);
        assert_eq!(entries[0]["previous_id"], second.id);
        upgraded.store.pool.close().await;
    }
    Ok(())
}
