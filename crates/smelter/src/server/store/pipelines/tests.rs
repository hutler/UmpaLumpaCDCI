use super::*;
mod accelerators;
use smelter_protocol::{Job, Source};
use sqlx::{Connection, sqlite::SqliteConnectOptions};

#[tokio::test]
async fn disk_check_uses_one_eligible_slot_and_revalidates_before_assignment() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let mut spec = plan(&[("build", &[])]);
    let req = &mut spec.jobs.get_mut("build").unwrap().requires;
    req.disk_mb = 512;
    req.labels.push("ue".into());
    db.submit(spec).await?;
    let mut caps = Capabilities {
        labels: vec!["ue".into()],
        disk_mb: 512,
        disk_measured_at_ms: Some(11),
        extension_registry: Some(smelter_protocol::ExtensionRegistry {
            revision: "a".repeat(64),
            status: ExtensionStatus::Ready,
            source_provider: true,
        }),
        ..Default::default()
    };
    let id = agent(&db, caps.clone()).await?;
    let other = agent(
        &db,
        Capabilities {
            disk_mb: 511,
            ..Default::default()
        },
    )
    .await?;
    let online = [id.clone(), other].into();
    assert!(matches!(db.dispatch(&id, false).await?, Dispatch::Refresh));
    // The previous job consumed space after Hello. Ready must veto the stale selection.
    caps.disk_mb = 0;
    caps.disk_measured_at_ms = Some(12);
    db.report(&id, Some(&caps)).await?;
    assert!(matches!(db.dispatch(&id, true).await?, Dispatch::Idle));
    let q = db.queue_snapshot(&online).await?;
    assert_eq!(
        q["waiting"][0]["disk"],
        serde_json::json!({
            "agent_id":id, "required_mb":512, "available_mb":0, "measured_at_ms":12
        })
    );
    caps.disk_measured_at_ms = None;
    db.report(&id, Some(&caps)).await?;
    let q = db.queue_snapshot(&online).await?;
    assert!(q["waiting"][0]["disk"]["available_mb"].is_null());
    caps.disk_mb = 512;
    db.report(&id, Some(&caps)).await?;
    assert!(matches!(db.dispatch(&id, false).await?, Dispatch::Refresh));
    assert!(matches!(db.dispatch(&id, true).await?, Dispatch::Assign(_)));
    assert!(
        db.queue_snapshot(&online).await?["waiting"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn isolation_is_a_hard_constraint_in_both_directions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let trusted = agent(
        &db,
        Capabilities {
            m2: true,
            ..Default::default()
        },
    )
    .await?;
    let isolated = agent(
        &db,
        Capabilities {
            m2: true,
            isolation: true,
            ..Default::default()
        },
    )
    .await?;
    let old = agent(&db, Capabilities::default()).await?;
    let mut spec = plan(&[("check", &[])]);
    spec.isolated = true;
    db.submit(spec).await?;
    assert!(db.assign(&old).await?.is_none());
    assert!(db.assign(&trusted).await?.is_none());
    let task = db.assign(&isolated).await?.unwrap();
    assert!(db.assignment(&task.run_id).await?.unwrap().isolated);
    db.finish(&task.attempt_id.unwrap(), Some(0), None).await?;
    let mut patched = plan(&[("build", &[])]);
    patched.sources.push(Source {
        lfs: true,
        ..Default::default()
    });
    db.submit(patched).await?;
    assert!(db.assign(&old).await?.is_none());
    db.enqueue(&["cmd".into()]).await?;
    assert!(db.assign(&isolated).await?.is_none());
    assert_eq!(
        db.assign(&trusted).await?.unwrap().name.as_deref(),
        Some("build")
    );
    db.pool.close().await;
    Ok(())
}

fn plan(names: &[(&str, &[&str])]) -> Plan {
    Plan {
        version: 1,
        jobs: names
            .iter()
            .map(|(name, needs)| {
                (
                    name.to_string(),
                    Job {
                        needs: needs.iter().map(|n| n.to_string()).collect(),
                        command: vec!["test".into()],
                        timeout_secs: 10,
                        ..Default::default()
                    },
                )
            })
            .collect(),
        ..Default::default()
    }
}

async fn agent(store: &Store, caps: Capabilities) -> Result<String> {
    let id = store
        .register(&store.issue().await?.token)
        .await?
        .unwrap()
        .agent_id;
    store.report(&id, Some(&caps)).await?;
    Ok(id)
}

#[tokio::test]
async fn history_omits_inventory_from_new_and_legacy_rows() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let caps = Capabilities {
        os: "linux".into(),
        cache: vec!["private-checkout".into()],
        extension_wire: Some(1),
        extensions: (0..3)
            .map(|i| smelter_protocol::extensions::Identity {
                id: "private.step".into(),
                kind: "step".into(),
                version: format!("1.0.{i}"),
                sha256: "a".repeat(64),
            })
            .collect(),
        ..Default::default()
    };
    let worker = agent(&db, caps.clone()).await?;
    let pipeline = db.submit(plan(&[("plain", &[])])).await?;
    let assigned = db.assign(&worker).await?.unwrap();
    let old = serde_json::to_string(&caps)?;
    let stored: String = sqlx::query_scalar("SELECT capabilities FROM runs WHERE run_id=?")
        .bind(&assigned.run_id)
        .fetch_one(&db.pool)
        .await?;
    println!(
        "history environment, three installed versions: {} -> {} bytes",
        old.len(),
        stored.len()
    );
    assert!(stored.len() < old.len() / 2);
    assert_eq!(
        serde_json::from_str::<Capabilities>(&stored)?,
        Capabilities {
            os: "linux".into(),
            ..Default::default()
        }
    );
    // Simulate an existing 1.1.0 row. Filter at the shared read boundary, without rewriting the DB.
    sqlx::query("UPDATE runs SET capabilities=?")
        .bind(&old)
        .execute(&db.pool)
        .await?;
    for r in [
        assigned,
        db.list(10, None, true).await?.pop().unwrap(),
        db.pipeline(&pipeline.pipeline_id)
            .await?
            .unwrap()
            .runs
            .pop()
            .unwrap(),
    ] {
        assert_eq!(serde_json::to_string(&r.capabilities)?, stored);
    }
    let raw: String = sqlx::query_scalar("SELECT capabilities FROM runs")
        .fetch_one(&db.pool)
        .await?;
    assert_eq!(raw, old);
    db.pool.close().await;
    Ok(())
}

#[tokio::test]
async fn queue_recommends_only_pins_missing_on_one_possible_worker() -> Result<()> {
    use serde_json::json;
    use smelter_protocol::{StepSpec, extensions::Identity};
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let pin = |kind: &str| Identity {
        id: format!("example.{kind}"),
        kind: kind.into(),
        version: "1.0.0".into(),
        sha256: "a".repeat(64),
    };
    let source = pin("source");
    let step = pin("step");
    let mut spec = plan(&[("convert", &[])]);
    spec.sources.push(Source {
        kind: "extension".into(),
        extension: Some(source.id.clone()),
        pin: Some(source.clone()),
        ..Default::default()
    });
    spec.extension_wire = Some(1);
    let job = spec.jobs.get_mut("convert").unwrap();
    job.command.clear();
    job.requires.gpu = true;
    job.step = Some(StepSpec {
        extension: step.id.clone(),
        recipe: "uppercase".into(),
        pin: Some(step.clone()),
    });
    let caps = Capabilities {
        gpu: true,
        m2: true,
        extension_wire: Some(1),
        extensions: vec![source.clone()],
        ..Default::default()
    };
    let a = agent(&db, caps.clone()).await?;
    let b = agent(
        &db,
        Capabilities {
            gpu: true,
            ..Default::default()
        },
    )
    .await?;
    let online = [a.clone(), b.clone()].into();
    db.enqueue(&["test".into()]).await?;
    let busy = db.assign(&a).await?.unwrap();
    db.submit(spec).await?;
    let queue = db.queue_snapshot(&online).await?;
    let item = &queue["waiting"][0];
    assert_eq!(item["extension_agent_id"], a);
    assert_eq!(item["missing_extensions"], json!([step]));
    let mut other = caps.clone();
    other.extensions = vec![step.clone()];
    db.report(&b, Some(&other)).await?;
    let queue = db.queue_snapshot(&online).await?;
    assert_eq!(queue["waiting"][0]["extension_agent_id"], b);
    assert_eq!(queue["waiting"][0]["missing_extensions"], json!([source]));
    other.extensions.push(source.clone());
    db.report(&a, Some(&other)).await?;
    let queue = db.queue_snapshot(&online).await?;
    assert_eq!(queue["waiting"][0]["reasons"], json!(["busy"]));
    assert!(queue["waiting"][0].get("missing_extensions").is_none());
    db.finish(&busy.attempt_id.unwrap(), Some(0), None).await?;
    sqlx::query("INSERT INTO agent_drain(agent_id) VALUES (?)")
        .bind(&a)
        .execute(&db.pool)
        .await?;
    for bad in [
        Capabilities {
            gpu: false,
            ..caps.clone()
        },
        Capabilities {
            isolation: true,
            ..caps.clone()
        },
    ] {
        db.report(&b, Some(&bad)).await?;
        let queue = db.queue_snapshot(&online).await?;
        let item = &queue["waiting"][0];
        assert!(item.get("missing_extensions").is_none());
        assert!(
            item["reasons"]
                .as_array()
                .unwrap()
                .contains(&json!("maintenance"))
        );
    }
    for bad in [
        Capabilities {
            extension_wire: Some(2),
            ..caps.clone()
        },
        Capabilities {
            extensions: vec![Identity {
                sha256: "b".repeat(64),
                ..source.clone()
            }],
            ..caps.clone()
        },
    ] {
        db.report(&b, Some(&bad)).await?;
        let queue = db.queue_snapshot(&online).await?;
        assert_eq!(
            queue["waiting"][0]["missing_extensions"],
            json!([source, step])
        );
        assert_eq!(queue["waiting"][0]["extension_agent_id"], b);
    }
    db.pool.close().await;
    Ok(())
}

#[tokio::test]
async fn pinned_steps_require_exact_worker_and_never_repeat_after_loss() -> Result<()> {
    use smelter_protocol::{StepSpec, extensions::Identity};
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let pin = Identity {
        id: "example.step".into(),
        kind: "step".into(),
        version: "1.0.0".into(),
        sha256: "a".repeat(64),
    };
    let mut spec = plan(&[("plain", &[]), ("step", &["plain"])]);
    spec.extension_wire = Some(1);
    let job = spec.jobs.get_mut("step").unwrap();
    job.command.clear();
    job.step = Some(StepSpec {
        extension: pin.id.clone(),
        recipe: "uppercase".into(),
        pin: Some(pin.clone()),
    });
    job.safe_retry = true; // Defend even if a stale plan somehow contains the flag.
    let pipeline = db.submit(spec).await?;
    let old = agent(&db, Capabilities::default()).await?;
    let plain = db.assign(&old).await?.unwrap();
    assert_eq!(plain.name.as_deref(), Some("plain"));
    db.finish(&plain.attempt_id.unwrap(), Some(0), None).await?;
    assert!(db.assign(&old).await?.is_none());
    let queue = db.queue_snapshot(&[old].into()).await?;
    assert_eq!(queue["waiting"][0]["reasons"][0], "extension");
    assert_eq!(
        queue["waiting"][0]["missing_extensions"][0],
        serde_json::json!(pin)
    );
    let caps = Capabilities {
        extension_wire: Some(1),
        extensions: vec![pin.clone()],
        m2: true,
        ..Default::default()
    };
    let worker = agent(&db, caps.clone()).await?;
    let mut wrong_hash = caps.clone();
    wrong_hash.extensions[0].sha256 = "b".repeat(64);
    let mut wrong_version = caps.clone();
    wrong_version.extensions[0].version = "1.0.1".into();
    let wrong_wire = Capabilities {
        extension_wire: Some(2),
        ..caps.clone()
    };
    for wrong in [wrong_hash, wrong_version, wrong_wire] {
        db.report(&worker, Some(&wrong)).await?;
        assert!(db.assign(&worker).await?.is_none());
    }
    let mut negotiated = caps.clone();
    negotiated.extension_registry = Some(smelter_protocol::ExtensionRegistry {
        revision: "1".repeat(64),
        status: ExtensionStatus::Ready,
        source_provider: true,
    });
    db.report(&worker, Some(&negotiated)).await?;
    assert!(matches!(
        db.dispatch(&worker, false).await?,
        Dispatch::Refresh
    ));
    negotiated.extensions.clear();
    db.report(&worker, Some(&negotiated)).await?;
    assert!(matches!(db.dispatch(&worker, true).await?, Dispatch::Idle));
    // An M7 agent has no challenge support and must still handle legacy pins.
    db.report(&worker, Some(&caps)).await?;
    let Dispatch::Assign(task) = db.dispatch(&worker, false).await? else {
        panic!("legacy agent not assigned")
    };
    let assignment = db.assignment(&task.run_id).await?.unwrap();
    assert_eq!(assignment.step.unwrap().pin, Some(pin));
    db.lost(&task.attempt_id.unwrap()).await?;
    assert!(db.assign(&worker).await?.is_none());
    let saved = db.pipeline(&pipeline.pipeline_id).await?.unwrap();
    assert_eq!(saved.status, Status::Lost);
    assert_eq!(saved.runs.len(), 2);
    db.pool.close().await;
    Ok(())
}

#[test]
fn snapshot_source_requires_explicit_support() {
    let mut spec = plan(&[("compile", &[])]);
    spec.sources.push(Source {
        kind: "extension".into(),
        provider: Some("snapshot".into()),
        ..Default::default()
    });
    let mut agent = Capabilities {
        m2: true,
        ..Default::default()
    };
    assert!(!compatible(&agent, &spec));
    agent.extension_registry = Some(smelter_protocol::ExtensionRegistry {
        revision: "c".repeat(64),
        status: ExtensionStatus::Ready,
        source_provider: false,
    });
    assert!(!compatible(&agent, &spec));
    agent.extension_registry.as_mut().unwrap().source_provider = true;
    assert!(compatible(&agent, &spec));
    agent.extension_registry.as_mut().unwrap().status = ExtensionStatus::Invalid;
    assert!(!compatible(&agent, &spec));
}

#[tokio::test]
async fn migration_preserves_legacy_history() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut conn = sqlx::SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(dir.path().join("smelter.db"))
            .create_if_missing(true),
    )
    .await?;
    sqlx::raw_sql(include_str!("../../001_initial.sql"))
        .execute(&mut conn)
        .await?;
    sqlx::query(
        "INSERT INTO runs (run_id,job_id,command,created_at,status,exit_code)
        VALUES ('old','job','[\"old command\"]',123,'succeeded',0)",
    )
    .execute(&mut conn)
    .await?;
    conn.close().await?;
    let db = Store::open(dir.path()).await?;
    let legacy = db.get("old").await?.unwrap();
    assert_eq!(legacy.status, Status::Succeeded);
    assert_eq!(legacy.command, ["old command"]);
    assert_eq!(legacy.created_at, 123);
    assert!(legacy.pipeline_id.is_none());
    db.pool.close().await;
    Ok(())
}

#[tokio::test]
async fn parallel_jobs_release_dependent_only_after_all_succeed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let a = agent(&db, Capabilities::default()).await?;
    let b = agent(&db, Capabilities::default()).await?;
    let p = db
        .submit(plan(&[("a", &["b", "c"]), ("b", &[]), ("c", &[])]))
        .await?;
    let (b_run, c_run) = tokio::try_join!(db.assign(&a), db.assign(&b))?;
    let (b_run, c_run) = (b_run.unwrap(), c_run.unwrap());
    assert_ne!(b_run.name, c_run.name);
    assert_ne!(b_run.name.as_deref(), Some("a"));
    assert_ne!(c_run.name.as_deref(), Some("a"));
    db.finish(&b_run.attempt_id.unwrap(), Some(0), None).await?;
    assert!(db.assign(&a).await?.is_none());
    db.finish(&c_run.attempt_id.unwrap(), Some(0), None).await?;
    let last = db.assign(&a).await?.unwrap();
    assert_eq!(last.name.as_deref(), Some("a"));
    db.finish(&last.attempt_id.unwrap(), Some(0), None).await?;
    let saved = db.pipeline(&p.pipeline_id).await?.unwrap();
    assert_eq!(saved.status, Status::Succeeded);
    let again = db.submit(saved.plan).await?;
    assert_eq!(p.plan, again.plan);
    assert_ne!(p.pipeline_id, again.pipeline_id);
    assert_ne!(p.runs[0].job_id, again.runs[0].job_id);
    db.pool.close().await;
    Ok(())
}

#[tokio::test]
async fn cancellation_prevents_retry_after_disconnect() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let id = agent(&db, Capabilities::default()).await?;
    let mut spec = plan(&[("build", &[])]);
    spec.jobs.get_mut("build").unwrap().safe_retry = true;
    let pipeline = db.submit(spec).await?;
    let run = db.assign(&id).await?.unwrap();
    db.cancel(&run.run_id).await?;
    db.lost(run.attempt_id.as_ref().unwrap()).await?;
    assert!(db.assign(&id).await?.is_none());
    let result = db.pipeline(&pipeline.pipeline_id).await?.unwrap();
    assert_eq!(result.runs.len(), 1);
    assert_eq!(result.runs[0].reason.as_deref(), Some("cancel requested"));
    Ok(())
}

#[tokio::test]
async fn safe_job_gets_one_new_attempt_and_ignores_stale_success() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let a = agent(&db, Capabilities::default()).await?;
    let mut spec = plan(&[("a", &[]), ("b", &["a"]), ("c", &["b"])]);
    spec.jobs.get_mut("a").unwrap().safe_retry = true;
    let p = db.submit(spec).await?;
    let first = db.assign(&a).await?.unwrap();
    let old = first.attempt_id.unwrap();
    db.lost(&old).await?;
    let next = db.assign(&a).await?.unwrap();
    assert_eq!(first.job_id, next.job_id);
    assert_ne!(first.run_id, next.run_id);
    let attempt = next.attempt_id.unwrap();
    assert_ne!(old, attempt);
    db.finish(&old, Some(0), None).await?;
    assert_eq!(db.get(&next.run_id).await?.unwrap().status, Status::Running);
    db.lost(&attempt).await?;
    let result = db.pipeline(&p.pipeline_id).await?.unwrap();
    assert_eq!(result.status, Status::Lost);
    assert_eq!(
        result
            .runs
            .iter()
            .filter(|r| r.status == Status::Lost)
            .count(),
        2
    );
    assert_eq!(
        result
            .runs
            .iter()
            .filter(|r| r.status == Status::Cancelled)
            .count(),
        2
    );
    assert!(db.assign(&a).await?.is_none());
    db.pool.close().await;
    Ok(())
}

#[tokio::test]
async fn timeout_fails_and_publication_never_automatically_repeats() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let a = agent(&db, Capabilities::default()).await?;
    let mut spec = plan(&[("a", &[]), ("publish", &[])]);
    spec.jobs.get_mut("publish").unwrap().publish = true;
    db.submit(spec).await?;
    let first = db.assign(&a).await?.unwrap();
    let attempt = first.attempt_id.unwrap();
    db.timeout(&attempt).await?;
    db.finish(&attempt, Some(0), None).await?;
    let timed_out = db.get(&first.run_id).await?.unwrap();
    assert_eq!(timed_out.status, Status::Failed);
    assert_eq!(timed_out.reason.as_deref(), Some("timeout"));
    let publication = db.assign(&a).await?.unwrap();
    db.lost(&publication.attempt_id.unwrap()).await?;
    assert!(
        db.get(&publication.run_id)
            .await?
            .unwrap()
            .reason
            .unwrap()
            .contains("verify")
    );
    assert!(db.assign(&a).await?.is_none());
    db.pool.close().await;
    Ok(())
}

#[tokio::test]
async fn constraints_and_warm_cache_preference_respect_free_slots() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let src = "test.git".to_owned();
    let mut caps = Capabilities {
        os: "linux".into(),
        labels: vec!["dev".into()],
        memory_mb: 32,
        disk_mb: 512,
        gpu: true,
        tools: BTreeMap::from([("sdk".into(), "9".into())]),
        ..Default::default()
    };
    let cold = agent(&db, caps.clone()).await?;
    caps.cache.push(src.clone());
    let warm = agent(&db, caps.clone()).await?;
    let req = Requirements {
        os: Some("linux".into()),
        labels: caps.labels.clone(),
        memory_mb: 32,
        disk_mb: 512,
        gpu: true,
        tools: caps.tools.clone(),
    };
    let mut spec = plan(&[("a", &[]), ("b", &[])]);
    for job in spec.jobs.values_mut() {
        job.requires = req.clone()
    }
    spec.sources.push(Source {
        url: src,
        ..Default::default()
    });
    db.submit(spec).await?;
    assert!(db.assign(&cold).await?.is_none());
    assert_eq!(
        db.assign(&warm).await?.unwrap().capabilities.as_ref(),
        Some(&super::super::history_environment(&caps))
    );
    assert!(db.assign(&cold).await?.is_some());
    for bad in [
        Capabilities {
            memory_mb: 31,
            ..caps.clone()
        },
        Capabilities {
            disk_mb: 511,
            ..caps.clone()
        },
        Capabilities {
            os: "windows".into(),
            ..caps.clone()
        },
        Capabilities {
            gpu: false,
            ..caps.clone()
        },
        Capabilities {
            labels: vec![],
            ..caps.clone()
        },
        Capabilities {
            tools: BTreeMap::from([("sdk".into(), "8".into())]),
            ..caps.clone()
        },
    ] {
        assert!(!supports(&bad, &req));
    }
    db.pool.close().await;
    Ok(())
}
