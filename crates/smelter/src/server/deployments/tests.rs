use super::super::{
    channels::tests::{assign_qa, server},
    operations,
};
use super::*;
use crate::deployment::{Provider, steam_destination};

struct Test {
    app: Shared,
    catalog: Catalog,
    dir: tempfile::TempDir,
}

impl Test {
    async fn new(count: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        super::super::init(dir.path(), "localhost").unwrap();
        let app = server(dir.path()).await;
        assign_qa(&app, "A").await;
        let catalog = Catalog {
            version: 1,
            targets: (1..=count)
                .map(|i| Target {
                    id: format!("t{i}"),
                    project: "tide".into(),
                    label: format!("Test {i}"),
                    provider: Provider::Steam,
                    destination: steam_destination(i as u32, 1),
                    fingerprint: fingerprint(&i).unwrap(),
                    rollback: true,
                    extension: None,
                })
                .collect(),
        };
        catalog.validate().unwrap();
        activate(&app.store, &catalog, "catalog_changed")
            .await
            .unwrap();
        Self { app, catalog, dir }
    }

    async fn status(&self) -> Snapshot {
        let mut conn = self.app.store.readers.acquire().await.unwrap();
        snapshot(&mut conn, &self.catalog, "tide").await.unwrap()
    }
    async fn approval(&self) -> Value {
        let s = self.status().await;
        let expected = s
            .targets
            .iter()
            .map(|t| (&t.target.id, &t.operation))
            .collect::<BTreeMap<_, _>>();
        json!({"project":"tide","action":"approve","assignment":s.assignment,"revision":s.revision,
            "sha256":s.sha256,"confirm":true,"request_id":Uuid::new_v4().to_string(),
            "expected":expected,"targets":expected.keys().collect::<Vec<_>>()})
    }
    async fn command(&self, cmd: &Value) -> Result<Value, Error> {
        change(
            State(self.app.clone()),
            Extension(Role::Publisher),
            Extension(self.catalog.clone()),
            Json(serde_json::from_value(cmd.clone()).unwrap()),
        )
        .await
        .map(|j| j.0)
    }
    async fn action(&self, action: &str, id: usize) -> Value {
        let s = self.status().await;
        let state = &s.targets[id];
        json!({"project":"tide","action":action,"assignment":state.assignment,"revision":s.revision,
            "targets":[state.target.id],"confirm":true,"operation":state.operation,
            "fingerprint":state.target.fingerprint,"delivery_version":2})
    }
    async fn send(&self, action: &str, id: usize) {
        self.command(&self.action(action, id).await).await.unwrap();
    }
    async fn events(&self, mut f: History) -> Value {
        f.project = "tide".into();
        history(State(self.app.clone()), Query(f)).await.unwrap().0
    }
    async fn activate(&self, catalog: &Catalog) {
        activate(&self.app.store, catalog, "catalog_changed")
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn stale_consent_cannot_retry_a_failed_attempt() {
    let t = Test::new(1).await;
    let first = t.approval().await;
    let mut legacy = first.clone();
    legacy.as_object_mut().unwrap().remove("expected");
    assert_eq!(t.command(&legacy).await.unwrap_err().0, UPGRADE.0);
    let mut other = first.clone();
    other["request_id"] = json!(Uuid::new_v4().to_string());
    let approved = t.command(&first).await.unwrap();
    let mut claim = t.action("claim", 0).await;
    claim.as_object_mut().unwrap().remove("delivery_version");
    assert_eq!(t.command(&claim).await.unwrap_err().0, UPGRADE.0);
    t.send("claim", 0).await;
    t.send("start_effect", 0).await;
    let mut report = t.action("report", 0).await;
    report["status"] = json!("failed");
    report["reason"] = json!("preparation_failed");
    assert_eq!(t.command(&report).await.unwrap_err().0, INVALID.0);
    report["reason"] = json!("not_published");
    t.command(&report).await.unwrap();
    assert_eq!(t.command(&first).await.unwrap(), approved);
    assert_eq!(t.status().await.targets[0].status, "failed");
    assert_eq!(t.command(&other).await.unwrap_err().0, STALE.0);
    let mut retry = t.approval().await;
    retry["request_id"] = first["request_id"].clone();
    assert_eq!(t.command(&retry).await.unwrap_err().0, STALE.0);
    let fresh = t.command(&t.approval().await).await.unwrap();
    assert_ne!(
        fresh["results"][0]["operation"],
        approved["results"][0]["operation"]
    );
}

#[tokio::test]
async fn catalog_generation_rejects_unsubmitted_forms_and_old_preparations() {
    let t = Test::new(1).await;
    let before = t.approval().await;
    let mut changed = t.catalog.clone();
    changed.targets[0].label = "Another label".into();
    t.activate(&changed).await;
    t.activate(&t.catalog).await;
    assert_eq!(t.command(&before).await.unwrap_err().0, STALE.0);
    let before_restore = t.approval().await;
    restore(&t.app.store).await.unwrap();
    t.activate(&t.catalog).await;
    assert_eq!(t.command(&before_restore).await.unwrap_err().0, STALE.0);

    t.command(&t.approval().await).await.unwrap();
    t.send("claim", 0).await;
    let old = t.action("start_effect", 0).await;
    t.activate(&changed).await;
    t.activate(&t.catalog).await;
    let fresh = t.action("start_effect", 0).await;
    assert_eq!(t.command(&old).await.unwrap_err().0, STALE.0);
    assert_eq!(t.command(&fresh).await.unwrap_err().0, STALE.0);
    let state = t.status().await.targets.remove(0);
    assert_eq!(state.status, "pending");
    assert_eq!(state.phase.as_deref(), Some("uncertain"));
    let mut reconcile = t.action("report", 0).await;
    reconcile["reason"] = json!("not_published");
    reconcile["status"] = json!("failed");
    t.command(&reconcile).await.unwrap();
}

#[tokio::test]
async fn upgrade_keeps_an_unchanged_legacy_queue() {
    let t = Test::new(1).await;
    t.command(&t.approval().await).await.unwrap();
    let hash = fingerprint(&t.catalog.targets).unwrap();
    sqlx::query("DELETE FROM deployment_catalogs")
        .execute(&t.app.store.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE deployment_events SET revision=?")
        .bind(&hash)
        .execute(&t.app.store.pool)
        .await
        .unwrap();
    t.activate(&t.catalog).await;
    let s = t.status().await;
    assert_eq!(s.revision, hash);
    assert_eq!(s.targets[0].status, "queued");
    t.send("claim", 0).await;
}

#[tokio::test]
async fn expiration_survives_catalog_reversal_and_target_removal() {
    let t = Test::new(2).await;
    t.command(&t.approval().await).await.unwrap();
    t.activate(&t.catalog).await;
    assert!(
        t.status()
            .await
            .targets
            .iter()
            .all(|s| s.status == "queued")
    );
    let mut changed = t.catalog.clone();
    changed.targets[0].label = "Changed".into();
    t.activate(&changed).await;
    t.activate(&t.catalog).await;
    assert!(
        t.status()
            .await
            .targets
            .iter()
            .all(|s| s.status == "expired")
    );
    t.command(&t.approval().await).await.unwrap();
    t.send("claim", 0).await;
    t.send("heartbeat", 0).await;
    assert!(t.status().await.targets[0].last_seen.is_some());
    t.activate(&Catalog::default()).await;
    t.activate(&t.catalog).await;
    let s = t.status().await;
    assert_eq!(s.targets[1].status, "expired");
    assert_eq!(s.targets[0].status, "pending");
    assert_eq!(s.targets[0].last_seen, None);
    assert_eq!(
        t.events(History::default()).await.as_array().unwrap().len(),
        9
    );
}

#[tokio::test]
async fn restore_cancels_legacy_queue_and_preserves_pending() -> anyhow::Result<()> {
    let t = Test::new(2).await;
    let root = tempfile::tempdir()?;
    let backup = root.path().join("backup");
    let restored = root.path().join("restored");
    let data = t.dir.path();
    t.command(&t.approval().await).await.unwrap();
    t.send("claim", 0).await;
    let run = t.status().await.targets.remove(0).run_id.unwrap();
    std::fs::write(t.app.store.log_path(&run), "fixture completed")?;
    // Simulate a 1.0.5 backup with no auxiliary tables.
    sqlx::raw_sql("DROP VIEW deployment_log; DROP TABLE deployment_detail; DROP TABLE deployment_approvals; DROP TABLE deployment_heartbeats; DROP TABLE deployment_catalogs; DROP TABLE deployment_bindings")
        .execute(&t.app.store.pool).await?;
    t.app.store.readers.close().await;
    t.app.store.pool.close().await;
    std::fs::write(
        data.join("destinations.json"),
        serde_json::to_vec(&t.catalog)?,
    )?;
    let meta = operations::backup(data, &backup, None).await?;
    operations::restore(&restored, &backup, meta["sha256"].as_str().unwrap()).await?;
    std::fs::rename(
        restored.join("destinations.json.disabled"),
        restored.join("destinations.json"),
    )?;
    let store = Store::open(&restored).await?;
    let _ = routes(&restored, &store).await?;
    let mut conn = store.readers.acquire().await?;
    let s = snapshot(&mut conn, &t.catalog, "tide").await.unwrap();
    assert_eq!(s.targets[0].status, "pending");
    assert_eq!(s.targets[1].status, "expired");
    assert_eq!(s.targets[1].reason.as_deref(), Some("backup_restored"));
    Ok(())
}

#[tokio::test]
async fn external_restore_expires_queue_and_keeps_receipt_binding() -> anyhow::Result<()> {
    let mut t = Test::new(2).await;
    for target in &mut t.catalog.targets {
        let binding = crate::deployment::External {
            build_receiver: false,
            identity: smelter_protocol::extensions::Identity {
                id: "example.delivery".into(),
                version: "1.0.0".into(),
                kind: "delivery".into(),
                sha256: fingerprint(&"module")?,
            },
            scope: fingerprint(&("folder", &target.id))?,
        };
        target.provider = Provider::External;
        target.destination = format!("external / {}", target.id);
        target.rollback = false;
        target.fingerprint = binding.profile(&target.id, &target.project)?;
        target.extension = Some(binding);
    }
    t.catalog.validate()?;
    let mut changed = t.catalog.clone();
    changed.targets[0]
        .extension
        .as_mut()
        .unwrap()
        .identity
        .version = "1.0.1".into();
    assert!(
        changed.validate().is_err(),
        "pin changed without updating the fingerprint"
    );
    t.activate(&t.catalog).await;
    t.command(&t.approval().await).await.unwrap();
    t.send("claim", 0).await;
    t.send("start_effect", 0).await;
    let first = t.status().await.targets.remove(0);
    let root = tempfile::tempdir()?;
    let backup = root.path().join("backup");
    let restored = root.path().join("restored");
    let data = t.dir.path();
    std::fs::write(
        t.app.store.log_path(first.run_id.as_ref().unwrap()),
        "fixture completed",
    )?;
    t.app.store.readers.close().await;
    t.app.store.pool.close().await;
    std::fs::write(
        data.join("destinations.json"),
        serde_json::to_vec(&t.catalog)?,
    )?;
    let meta = operations::backup(data, &backup, None).await?;
    operations::restore(&restored, &backup, meta["sha256"].as_str().unwrap()).await?;
    std::fs::rename(
        restored.join("destinations.json.disabled"),
        restored.join("destinations.json"),
    )?;
    let store = Store::open(&restored).await?;
    let _ = routes(&restored, &store).await?;
    let mut conn = store.readers.acquire().await?;
    let restored = snapshot(&mut conn, &t.catalog, "tide").await.unwrap();
    assert_eq!(restored.targets[0].operation, first.operation);
    assert_eq!(restored.targets[0].status, "pending");
    assert_eq!(restored.targets[0].phase.as_deref(), Some("sending"));
    assert_eq!(restored.targets[1].status, "expired");
    assert_eq!(
        restored.targets[1].reason.as_deref(),
        Some("backup_restored")
    );
    Ok(())
}

#[tokio::test]
async fn late_verify_is_idempotent_and_preserves_a_newer_pending_head() {
    let t = Test::new(1).await;
    t.command(&t.approval().await).await.unwrap();
    t.send("claim", 0).await;
    let mut report = t.action("report", 0).await;
    report["status"] = json!("uploaded");
    report["remote_id"] = json!("873");
    t.command(&report).await.unwrap();
    let mut verify = t.action("verify", 0).await;
    assign_qa(&t.app, "B").await;
    t.command(&t.approval().await).await.unwrap();
    t.send("claim", 0).await;
    let next = t.status().await.targets.remove(0);
    verify["remote_id"] = json!("999");
    assert_eq!(t.command(&verify).await.unwrap_err().0, STALE.0);
    verify["remote_id"] = json!("873");
    let mut wrong = verify.clone();
    wrong["fingerprint"] = json!("other");
    assert_eq!(t.command(&wrong).await.unwrap_err().0, STALE.0);
    let response = t.command(&verify).await.unwrap();
    assert_eq!(t.command(&verify).await.unwrap(), response);
    let s = t.status().await;
    assert_eq!(s.targets[0].status, "pending");
    assert_eq!(s.targets[0].operation, next.operation);
    assert_eq!(s.targets[0].phase.as_deref(), Some("preparing"));
    assert_eq!(s.targets[0].last_seen, next.last_seen);
    // The v1.0.5 query must still see B after rollback.
    let old:String=sqlx::query_scalar("SELECT operation FROM deployment_events WHERE project='tide' AND target='t1' ORDER BY seq DESC LIMIT 1")
        .fetch_one(&t.app.store.readers).await.unwrap();
    assert_eq!(Some(old), next.operation);
    let items = t.events(History::default()).await;
    assert_eq!(items.as_array().unwrap().len(), 6);
    assert_eq!(items[0]["status"], "verified");
    assert_eq!(items[0]["assignment"], verify["assignment"]);
    assert_eq!(items[1]["status"], "pending");
    t.send("start_effect", 0).await;
}

#[tokio::test]
async fn history_uses_stable_cursor_and_filters_across_sixty_four_targets() {
    let t = Test::new(64).await;
    t.command(&t.approval().await).await.unwrap();
    for i in 0..64 {
        t.send("claim", i).await;
        t.send("start_effect", i).await;
    }
    let old = t.events(History::default()).await;
    assert_eq!(old.as_array().unwrap().len(), 100);
    let mut seen = HashSet::new();
    let mut before = None;
    loop {
        let page = t
            .events(History {
                before,
                limit: Some(48),
                ..Default::default()
            })
            .await;
        for row in page["items"].as_array().unwrap() {
            assert!(seen.insert(row["seq"].as_i64().unwrap()));
        }
        if before.is_none() {
            let mut receipt = t.action("report", 0).await;
            receipt["status"] = json!("uploaded");
            receipt["remote_id"] = json!("872");
            t.command(&receipt).await.unwrap();
        }
        before = page["next"].as_i64();
        if before.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), 192);
    let s = t.status().await;
    let first = History {
        target: Some("t1".into()),
        assignment: s.assignment,
        operation: s.targets[0].operation.clone(),
        limit: Some(10),
        ..Default::default()
    };
    let items = t.events(first).await;
    assert_eq!(items["items"].as_array().unwrap().len(), 4);
    assert!(!seen.contains(&items["items"][0]["seq"].as_i64().unwrap()));
    assert_eq!(items["next"], Value::Null);
}

#[tokio::test]
async fn effect_requires_current_qa_and_untrusted_errors_are_rejected() {
    let t = Test::new(1).await;
    t.command(&t.approval().await).await.unwrap();
    t.send("claim", 0).await;
    let start = t.action("start_effect", 0).await;
    assign_qa(&t.app, "B").await;
    assert_eq!(t.command(&start).await.unwrap_err().0, STALE.0);
    let mut report = t.action("report", 0).await;
    report["status"] = json!("pending");
    report["reason"] = json!("unsafe provider output");
    assert_eq!(t.command(&report).await.unwrap_err().0, INVALID.0);
    report["reason"] = json!("receipt_unknown");
    t.command(&report).await.unwrap();
    let s = t.status().await;
    assert_eq!(s.targets[0].reason.as_deref(), Some("receipt_unknown"));
    assert_eq!(s.targets[0].last_seen, None);
    assert_eq!(s.targets[0].phase.as_deref(), Some("uncertain"));
    assert_eq!(t.command(&t.approval().await).await.unwrap_err().0, STALE.0);
}
