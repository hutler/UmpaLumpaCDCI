use super::*;
use smelter_protocol::{Acceleration, AcceleratorPin, AcceleratorSpec, ExtensionRegistry};

fn setup(mode: AcceleratorMode) -> (Plan, Capabilities) {
    let mut plan = plan(&[("build", &[])]);
    plan.sources.push(Source {
        kind: "git".into(),
        url: "https://example.org/ue".into(),
        path: "src".into(),
        branch: "main".into(),
        ..Default::default()
    });
    let job = plan.jobs.get_mut("build").unwrap();
    job.command = [
        "ubt",
        "Probe",
        "Win64",
        "Development",
        "-Project=src/Probe.uproject",
    ]
    .map(String::from)
    .to_vec();
    job.accelerator = Some(AcceleratorSpec {
        provider: "uba".into(),
        profile: "qa".into(),
        mode,
        pin: None,
    });
    let caps = Capabilities {
        os: "windows".into(),
        m2: true,
        extension_registry: Some(ExtensionRegistry {
            status: ExtensionStatus::Ready,
            revision: "private-test".into(),
            source_provider: false,
        }),
        accelerator_wire: Some(ACCELERATOR_WIRE),
        accelerators: vec![AcceleratorProfile {
            provider: "uba".into(),
            profile: "qa".into(),
            projects: vec![accelerator_project(&plan.sources)],
            ready: true,
            measured_at_ms: now_ms() as u64,
            pin: AcceleratorPin {
                wire: 1,
                version: "1.0".into(),
                sha256: "a".repeat(64),
            },
        }],
        ..Default::default()
    };
    (plan, caps)
}

#[tokio::test]
async fn queue_explains_every_refusal_and_refresh_is_authoritative() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let (plan, caps) = setup(AcceleratorMode::Required);
    db.submit(plan).await?;
    let id = agent(&db, caps.clone()).await?;
    let online = [id.clone()].into();
    for reason in [
        "accelerator_protocol",
        "accelerator_project",
        "accelerator_profile",
        "accelerator_stale",
        "accelerator_unavailable",
    ] {
        db.report(&id, Some(&caps)).await?;
        assert!(matches!(db.dispatch(&id, false).await?, Dispatch::Refresh));
        let mut bad = caps.clone();
        match reason {
            "accelerator_protocol" => bad.accelerator_wire = None,
            "accelerator_project" => bad.accelerators[0].projects.clear(),
            "accelerator_profile" => bad.accelerators[0].pin.wire = 2,
            "accelerator_stale" => bad.accelerators[0].measured_at_ms = 1,
            _ => bad.accelerators[0].ready = false,
        }
        db.report(&id, Some(&bad)).await?;
        assert!(db.assign(&id).await?.is_none());
        let q = db.queue_snapshot(&online).await?;
        assert_eq!(q["waiting"][0]["reasons"], serde_json::json!([reason]));
        assert_eq!(q["waiting"][0]["accelerator"]["mode"], "required");
        assert!(!q.to_string().contains("private-test"));
    }
    Ok(())
}

#[tokio::test]
async fn prefer_ranks_ready_before_cache_and_freezes_the_attempt() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let (plan, mut caps) = setup(AcceleratorMode::Prefer);
    db.submit(plan.clone()).await?;
    let ready = agent(&db, caps.clone()).await?;
    caps.cache.push(plan.sources[0].url.clone());
    caps.accelerators[0].ready = false;
    let fallback = agent(&db, caps.clone()).await?;
    assert!(db.assign(&fallback).await?.is_none());
    let first = db.assign(&ready).await?.unwrap();
    let attempt = first.attempt_id.as_deref().unwrap();
    assert!(first.capabilities.as_ref().unwrap().accelerators.is_empty());
    let pin = caps.accelerators[0].pin.clone();
    let mut changed = caps.clone();
    changed.accelerators[0].pin.sha256 = "b".repeat(64);
    db.report(&ready, Some(&changed)).await?;
    let a = db.assignment(&first.run_id).await?.unwrap();
    assert_eq!(a.accelerator.unwrap().pin, Some(pin));
    let report = Acceleration {
        started: true,
        remote: Some(4),
        incomplete: true,
        ..Default::default()
    };
    db.finish_attempt(attempt, Some(0), None, Some(&report))
        .await?;
    db.finish_attempt(attempt, Some(9), None, Some(&Acceleration::default()))
        .await?;
    let saved = db.get(&first.run_id).await?.unwrap();
    assert_eq!(saved.status, Status::Succeeded);
    assert_eq!(saved.acceleration, Some(report));
    db.report(&ready, None).await?;
    db.submit(plan.clone()).await?;
    caps.accelerators[0].projects.clear();
    db.report(&fallback, Some(&caps)).await?;
    assert!(db.assign(&fallback).await?.is_none());
    caps.accelerators[0]
        .projects
        .push(accelerator_project(&plan.sources));
    db.report(&fallback, Some(&caps)).await?;
    let second = db.assign(&fallback).await?.unwrap();
    db.lost(second.attempt_id.as_deref().unwrap()).await?;
    db.finish_attempt(
        second.attempt_id.as_deref().unwrap(),
        Some(0),
        None,
        Some(&Acceleration::default()),
    )
    .await?;
    let saved = db.get(&second.run_id).await?.unwrap();
    assert_eq!(saved.status, Status::Lost);
    assert!(saved.reason.unwrap().contains("leases"));
    assert!(saved.acceleration.is_none());
    assert!(db.assign(&fallback).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn cancellation_and_timeout_win_against_late_completion() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let (plan, caps) = setup(AcceleratorMode::Required);
    let id = agent(&db, caps).await?;
    for timeout in [false, true] {
        db.submit(plan.clone()).await?;
        let run = db.assign(&id).await?.unwrap();
        let attempt = run.attempt_id.unwrap();
        if timeout {
            db.timeout(&attempt).await?;
        } else {
            db.cancel(&run.run_id).await?;
        }
        let report = Acceleration {
            started: true,
            incomplete: true,
            ..Default::default()
        };
        db.finish_attempt(&attempt, Some(0), None, Some(&report))
            .await?;
        let saved = db.get(&run.run_id).await?.unwrap();
        assert_eq!(
            saved.status,
            if timeout {
                Status::Failed
            } else {
                Status::Cancelled
            }
        );
        assert_eq!(saved.acceleration, Some(report));
        assert!(db.assign(&id).await?.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn migration_gate_applies_to_event_and_registered_submissions_in_one_transaction()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut db = Store::open(dir.path()).await?;
    let (plan, _) = setup(AcceleratorMode::Required);
    db.block_accelerator_migration = true;
    for event in [true, false] {
        let mut tx = db.pool.begin().await?;
        let result = if event {
            db.submit_tx(&mut tx, plan.clone()).await
        } else {
            db.submit_project(&mut tx, plan.clone(), Some("demo"), true)
                .await
        };
        assert!(matches!(
            result.err().unwrap().downcast_ref::<MigrationDenied>(),
            Some(MigrationDenied::Blocked)
        ));
        tx.commit().await?;
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pipelines")
            .fetch_one(&db.pool)
            .await?,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA user_version")
            .fetch_one(&db.pool)
            .await?,
        9
    );
    db.block_accelerator_migration = false;
    let (a, b) = tokio::join!(db.submit(plan.clone()), db.submit(plan.clone()));
    a?;
    b?;
    db.block_accelerator_migration = true;
    db.submit(plan).await?;
    Ok(())
}

#[tokio::test]
async fn cancelled_accelerator_lost_before_finished_preserves_both_warnings() -> Result<()> {
    for restart in [false, true] {
        for timeout in [false, true] {
            let dir = tempfile::tempdir()?;
            let mut db = Store::open(dir.path()).await?;
            let (plan, caps) = setup(AcceleratorMode::Required);
            let id = agent(&db, caps).await?;
            db.submit(plan).await?;
            let run = db.assign(&id).await?.unwrap();
            let attempt = run.attempt_id.unwrap();
            if timeout {
                db.timeout(&attempt).await?;
            } else {
                db.cancel(&run.run_id).await?;
            }
            if restart {
                db.pool.close().await;
                drop(db);
                db = Store::open(dir.path()).await?;
            } else {
                db.lost(&attempt).await?;
            }
            db.finish_attempt(&attempt, Some(0), None, Some(&Acceleration::default()))
                .await?;
            let saved = db.get(&run.run_id).await?.unwrap();
            assert_eq!(saved.status, Status::Lost);
            let reason = saved.reason.unwrap();
            assert!(reason.contains(if timeout {
                "timeout"
            } else {
                "cancel requested"
            }));
            assert!(reason.contains("remote leases"));
            assert!(saved.acceleration.is_none());
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM runs")
                    .fetch_one(&db.pool)
                    .await?,
                1
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn opt_in_schema_guard_survives_restart_and_recovers_without_retry() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let (plan, caps) = setup(AcceleratorMode::Required);
    let mut invalid = plan.clone();
    invalid.jobs.get_mut("build").unwrap().safe_retry = true;
    assert!(db.submit(invalid).await.is_err());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA user_version")
            .fetch_one(&db.pool)
            .await?,
        9
    );
    let p = db.submit(plan).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA user_version")
            .fetch_one(&db.pool)
            .await?,
        10
    );
    let id = agent(&db, caps).await?;
    assert!(db.assign(&id).await?.is_some());
    db.pool.close().await;
    drop(db);
    let db = Store::open(dir.path()).await?;
    let restored = db.pipeline(&p.pipeline_id).await?.unwrap();
    assert_eq!(restored.runs.len(), 1);
    assert_eq!(restored.runs[0].status, Status::Lost);
    assert!(restored.runs[0].accelerator.as_ref().unwrap().pin.is_some());
    Ok(())
}
