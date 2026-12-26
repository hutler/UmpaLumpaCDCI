use super::*;
use smelter_protocol::{Job, Source};

const WINDOWS: &str = include_str!("windows.txt");
const LINUX: &str = include_str!("linux.txt");

#[test]
fn localized_compiler_and_engine_crash_locations() {
    let msvc = parser::diagnostic(
        r"1>Main.cpp(5,2): неустранимая ошибка C1083: file not found [C:\agent\Demo.vcxproj]",
        None,
    )
    .unwrap();
    let msvc = json!(msvc);
    assert_eq!(msvc["severity"], "fatal");
    assert_eq!(msvc["message"], "file not found");
    let engine = parser::diagnostic(
        r"LogWindows: Error: Fatal error: [File:C:\Engine\Assertion.cpp] [Line: 385] invalid object",
        None,
    ).unwrap();
    let engine = json!(engine);
    assert_eq!(engine["tool"], "unreal");
    assert_eq!(engine["severity"], "fatal");
    assert_eq!(engine["file"], "C:/Engine/Assertion.cpp");
    assert_eq!(engine["line"], 385);
}

async fn raw(db: &Store, log: &str) -> Result<Value> {
    let run = db.enqueue(&["build".into()]).await?;
    std::fs::write(db.log_path(&run.run_id), log)?;
    Ok(report(db, &run.run_id).await?.unwrap())
}

#[tokio::test]
async fn standalone_runs_only_compare_the_same_argv() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let first = raw(&db, "x.c:7: warning: unused\n").await?;
    let first = first["run_id"].as_str().unwrap();
    sqlx::query("UPDATE runs SET status='succeeded' WHERE run_id=?")
        .bind(first)
        .execute(&db.pool)
        .await?;
    let old = db.enqueue(&["another-command".into()]).await?;
    assert!(report(&db, &old.run_id).await?.unwrap()["baseline_run_id"].is_null());
    let current = raw(&db, "x.c:7: warning: unused\n").await?;
    assert_eq!(current["baseline_run_id"], first);
    assert_eq!(current["errors"][0]["is_new"], false);
    db.pool.close().await;
    Ok(())
}

#[tokio::test]
async fn changes_distinguish_shelf_versions_and_never_include_patch_text() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let mut plan = Plan {
        version: 1,
        isolated: true,
        ..Default::default()
    };
    plan.jobs.insert("run".into(), Job::default());
    plan.sources.push(Source {
        path: "assets".into(),
        kind: "lode".into(),
        url: "https://test.example/game".into(),
        revision: "23".into(),
        shelf: Some(smelter_protocol::Shelf { id: 17, version: 2 }),
        ..Default::default()
    });
    plan.sources.push(Source {
        path: "src".into(),
        kind: "git".into(),
        url: "https://test.example/repo".into(),
        ..Default::default()
    });
    let prev = db.submit(plan.clone()).await?;
    let id = &prev.runs[0].run_id;
    std::fs::write(db.log_path(id), "ok")?;
    sqlx::query("UPDATE runs SET status='succeeded' WHERE run_id=?")
        .bind(id)
        .execute(&db.pool)
        .await?;
    plan.config_hash = "new".into();
    plan.sources[0].shelf.as_mut().unwrap().version = 3;
    plan.sources[1].patches.push("source fragment".into());
    let next = db.submit(plan).await?;
    let data = report(&db, &next.runs[0].run_id).await?.unwrap();
    assert_eq!(data["baseline_run_id"], *id);
    assert_eq!(data["changes"][0]["from_shelf"]["version"], 2);
    assert_eq!(data["changes"][0]["to_shelf"]["version"], 3);
    assert_eq!(data["changes"][1]["patches_changed"], true);
    assert!(!data.to_string().contains("source fragment"));
    db.pool.close().await;
    Ok(())
}

#[tokio::test]
async fn windows_and_linux_files_keep_exact_log_offsets() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let win = format!("Старт 🌀\r\n{}", WINDOWS.replace('\n', "\r\n"));
    let linux = format!(
        "Старт 🌀\n{}",
        LINUX.replace("error:", "\x1b[31merror:\x1b[0m")
    );
    let a = raw(&db, &win).await?;
    let b = raw(&db, &linux).await?;
    for (report, log) in [(&a, win), (&b, linux)] {
        let first = &report["errors"][0];
        assert_eq!(first["file"], "game/Source/Main.cpp");
        assert_eq!(first["line"], 42);
        assert_eq!(first["column"], 9);
        assert_eq!(first["severity"], "error");
        assert_eq!(first["log_line"], 3);
        assert!(first["is_new"].is_null());
        for item in report["errors"]
            .as_array()
            .unwrap()
            .iter()
            .chain(report["tests"].as_array().unwrap())
        {
            let offset = item["offset"].as_u64().unwrap() as usize;
            let number = item["log_line"].as_u64().unwrap() as usize;
            let id = report["run_id"].as_str().unwrap();
            assert_eq!(
                item["log_url"],
                format!("/api/v1/runs/{id}/log?offset={offset}")
            );
            assert_eq!(item["web_url"], format!("/runs/{id}?offset={offset}"));
            assert_eq!(log[offset..].lines().next(), log.lines().nth(number - 1));
        }
    }
    assert_eq!(a["errors"][0]["count"], 2);
    assert_eq!(a["errors"][0]["code"], "C2065");
    assert_eq!(a["errors"][1]["file"], "C:/Build Root/Game/Header.h");
    assert_eq!(a["errors"][1]["severity"], "fatal");
    assert_eq!(a["errors"][2]["code"], "LNK1104");
    assert_eq!(a["errors"][3]["tool"], "unity");
    assert_eq!(a["errors"][4]["file"], "C:/Game/Content/Bad.uasset");
    assert_eq!(a["errors"][5]["tool"], "unreal");
    assert_eq!(a["errors"][6]["tool"], "unreal");
    assert_eq!(a["metrics"]["error_count"], 8);
    assert_eq!(a["tests"][0]["name"], "Smoke");
    assert_eq!(a["tests"][0]["status"], "failed");
    assert_eq!(b["errors"][0]["tool"], "clang");
    assert_eq!(b["errors"][1]["line"], 11);
    assert_eq!(b["errors"][1]["severity"], "warning");
    assert_eq!(b["errors"][2]["severity"], "fatal");
    assert_eq!(b["errors"][3]["tool"], "cmake");
    assert_eq!(b["errors"][3]["line"], 31);
    assert_eq!(b["metrics"]["tests_passed"], 2);
    assert_eq!(b["metrics"]["tests_skipped"], 1);
    assert_eq!(b["metrics"]["tests_failed"], 1);
    assert!(report(&db, "../bogus").await?.is_none());
    db.pool.close().await;
    Ok(())
}

#[tokio::test]
async fn oversized_line_cannot_forge_a_location_in_the_middle() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let log = format!(
        "{}fake.cpp:1:1: error: skip\nsrc.cpp:21:4: error: real",
        "X".repeat(MAX_LINE as usize)
    );
    let r = raw(&db, &log).await?;
    assert_eq!(r["metrics"]["log_lines"], 2);
    assert_eq!(r["metrics"]["error_count"], 1);
    assert_eq!(r["truncated"], true);
    assert_eq!(r["errors"][0]["file"], "src.cpp");
    assert_eq!(r["errors"][0]["offset"], log.find("src.cpp").unwrap());
    db.pool.close().await;
    Ok(())
}

async fn step(db: &Store, project: &str, rev: &str, log: &str) -> Result<String> {
    let mut plan = Plan {
        version: 1,
        config_hash: rev.to_owned(),
        ..Default::default()
    };
    plan.sources.push(Source {
        kind: "git".into(),
        url: "https://example.test/project".into(),
        revision: rev.to_owned(),
        path: "game".into(),
        ..Default::default()
    });
    plan.jobs.insert(
        "compile".into(),
        Job {
            command: vec!["build".into(), rev.to_owned()],
            ..Default::default()
        },
    );
    let mut tx = db.pool.begin().await?;
    let p = db
        .submit_project(&mut tx, plan, Some(project), true)
        .await?;
    tx.commit().await?;
    let id = p.runs[0].run_id.clone();
    sqlx::query("UPDATE runs SET status='running',attempt_id=? WHERE run_id=?")
        .bind(&id)
        .bind(&id)
        .execute(&db.pool)
        .await?;
    std::fs::write(db.log_path(&id), log.replace("<id>", &id))?;
    Ok(id)
}

#[tokio::test]
async fn compare_to_last_green_at_submission_even_after_restart() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db = Store::open(temp.path()).await?;
    let warning = "/tmp/agent/work/<id>/src/main.cpp:2: warning: old\n";
    let green = step(&db, "Game", "v1", warning).await?;
    db.finish(&green, Some(0), None).await?;
    let other = step(&db, "Other", "v2", "").await?;
    db.finish(&other, Some(0), None).await?;
    let late = step(&db, "Game", "v3", "").await?;
    let failed = step(
        &db,
        "Game",
        "v4",
        &format!("{warning}src/main.cpp:3:1: error: new"),
    )
    .await?;
    db.finish(&late, Some(0), None).await?;
    db.finish(&failed, Some(1), None).await?;
    db.pool.close().await;
    let db = Store::open(temp.path()).await?;
    let r = report(&db, &failed).await?.unwrap();
    assert_eq!(r["baseline_run_id"], green);
    assert_eq!(r["errors"][0]["is_new"], false);
    assert_eq!(r["errors"][1]["is_new"], true);
    assert_eq!(r["changes"][0]["from"], "v1");
    assert_eq!(r["changes"][0]["to"], "v4");
    assert!(r["metrics"]["duration_ms"].is_number());
    assert!(r["metrics"]["queue_ms"].is_number());
    assert_eq!(r["status"], "failed");
    db.pool.close().await;
    Ok(())
}
