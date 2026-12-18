use super::*;
use sha2::{Digest, Sha256};
use smelter_protocol::{Capabilities, Job, Plan, Run};

fn events() -> String {
    [
        json!({"event":"build","version":1,"package":"game.bin","sha256":digest("build"),
              "engine":"demo","compiler":"clang","sdk":"sdk","os":"linux","cpu":"zen","gpu":"RTX","driver":"621"}),
        json!({"event":"scene","camera":"fixed","scene":"intro","time_ms":1000,"seed":42,"settings":"high","warmup":5}),
        json!({"event":"frame","ms":1.0}),
        json!({"event":"frame","ms":11.0}),
        json!({"event":"frame","ms":3.0}),
        json!({"event":"result","status":"passed","max_bytes":10,"max_frame_ms":4.0,"max_diff":0.1}),
    ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n")
}

#[test]
fn event_order_limits_and_hardware_are_checked() -> Result<()> {
    let data = events();
    let game = Game::parse(data.as_bytes())?;
    assert_eq!(game.median, Some(3.0));
    assert!(game.timed());
    for bad in [
        data.replace("build", "unexpected"),
        data.replace("11.0", "-1"),
        data.replace("11.0", "1e999"),
        data.replace("0.1", "1.1"),
        data.replace("3.0", "3.0,\"secret\":\"no\""),
        data.replace("3.0", "3.0,\"ms\":1"),
        data.replace("intro", ""),
        data.replace("passed", "hung"),
        format!("{data}\n{data}"),
        format!("\n{data}"),
        data.lines().take(5).collect::<Vec<_>>().join("\n"),
    ] {
        assert!(Game::parse(bad.as_bytes()).is_err(), "{bad}");
    }
    for unknown in [
        "software",
        "unknown",
        "llvmpipe 17",
        "Microsoft Basic Render Driver",
    ] {
        assert!(!Game::parse(data.replace("RTX", unknown).as_bytes())?.timed());
    }
    Ok(())
}

#[test]
fn junit_counts_cases_without_trusting_totals() -> Result<()> {
    let data=br#"<testsuites tests="4" failures="1" errors="1" skipped="1">
        <testsuite><testcase name="ok"/><testcase name="broken"><failure message="exit 9"/></testcase></testsuite>
        <testsuite><testcase name="missing"><skipped/></testcase><testcase name="timeout"><error>hung</error></testcase></testsuite>
        </testsuites>"#;
    let summary = Junit::parse(data)?;
    assert_eq!((summary.passed, summary.failed, summary.skipped), (1, 2, 1));
    assert_eq!(summary.failures, ["broken: exit 9", "timeout: hung"]);
    for invalid in [
        "<testsuite/>",
        "<testsuite><testcase/></testsuite>",
        "<testsuite tests='0'><testcase name='ok'/></testsuite>",
        "<testsuite failures='0'><testcase name='oops'><failure/></testcase></testsuite>",
        "<testsuite><testcase name='bad'><skipped/><failure/></testcase></testsuite>",
        "<testsuite><testcase name='bad'><fail/></testcase></testsuite>",
        "<!DOCTYPE a [<!ENTITY x 'test'>]><testsuite><testcase name='&x;'/></testsuite>",
    ] {
        assert!(Junit::parse(invalid.as_bytes()).is_err());
    }
    Ok(())
}

fn screen(value: u8) -> Result<Vec<u8>> {
    let mut buffer = Vec::new();
    let mut encoder = png::Encoder::new(&mut buffer, 2, 1);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()?
        .write_image_data(&[value, 2, 3, 10, 11, 12])?;
    Ok(buffer)
}

#[test]
fn png_noise_cutoff_and_validation() -> Result<()> {
    let frame = Image::decode(&screen(10)?)?;
    for (value, diff) in [(7, 0.), (13, 0.), (14, 0.5), (0, 0.5)] {
        assert_eq!(
            frame
                .compare(&Image::decode(&screen(value)?)?)
                .unwrap()
                .diff,
            diff
        );
    }
    let mut truncated = screen(10)?;
    truncated.truncate(truncated.len() - 8);
    assert!(Image::decode(&truncated).is_err());
    assert!(Image::decode(b"not PNG").is_err());
    Ok(())
}

async fn run(store: &Store, agent: &str, events: &str, pixel: u8) -> Result<Run> {
    submit(store, agent, events, Some(pixel)).await
}

async fn submit(store: &Store, agent: &str, events: &str, pixel: Option<u8>) -> Result<Run> {
    let bytes = screen(pixel.unwrap_or_default())?;
    let data = [
        ("game.bin", b"build".as_slice()),
        ("game.jsonl", events.as_bytes()),
        (
            "junit.xml",
            b"<testsuite><testcase name='test'/></testsuite>",
        ),
        ("screen.png", bytes.as_slice()),
    ];
    let job = Job {
        command: vec!["test".to_owned()],
        artifacts: data
            .iter()
            .map(|(path, _)| path.to_string())
            .chain(["crash.dmp".to_owned()])
            .collect(),
        timeout_secs: 30,
        ..Default::default()
    };
    let spec = Plan {
        version: 1,
        config_hash: "test".into(),
        jobs: [("game".to_owned(), job)].into(),
        ..Default::default()
    };
    store.submit(spec).await?;
    let run = store.assign(agent).await?.unwrap();
    let attempt = run.attempt_id.as_deref().unwrap();
    tokio::fs::create_dir_all(artifacts::directory(store)).await?;
    for (path, bytes) in data {
        if path == "screen.png" && pixel.is_none() {
            continue;
        }
        let hash = format!("{:x}", Sha256::digest(bytes));
        tokio::fs::write(artifacts::directory(store).join(&hash), bytes).await?;
        sqlx::query("INSERT INTO artifacts VALUES (?,?,?,?,?,?)")
            .bind(&run.run_id)
            .bind(&run.job_id)
            .bind(attempt)
            .bind(path)
            .bind(hash)
            .bind(bytes.len() as i64)
            .execute(&store.pool)
            .await?;
    }
    let reason = artifacts::assess(store, &run.run_id, true).await?;
    store.finish(attempt, Some(0), reason).await?;
    Ok(store.get(&run.run_id).await?.unwrap())
}

async fn report(store: &Store, run: &Run) -> Result<Value> {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT report FROM game_reports WHERE run_id=? AND attempt_id=?")
            .bind(&run.run_id)
            .bind(&run.attempt_id)
            .fetch_one(&store.pool)
            .await?;
    Ok(serde_json::from_str(raw.as_deref().unwrap_or("null"))?)
}

#[tokio::test]
async fn failed_and_incomplete_games_never_enter_green_history() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let agent = db
        .register(&db.issue().await?.token)
        .await?
        .unwrap()
        .agent_id;
    db.report(&agent, Some(&Capabilities::default())).await?;
    let data = events();
    let missing = submit(&db, &agent, &data, None).await?;
    assert_eq!(missing.reason.as_deref(), Some(INVALID));
    for mode in ["crash", "timeout", "failed"] {
        let run = submit(&db, &agent, &data.replace("passed", mode), None).await?;
        assert_eq!(run.status, smelter_protocol::Status::Failed);
        let summary = report(&db, &run).await?;
        assert_eq!(summary["result"]["status"], mode);
        assert_eq!(summary["verdict"], "failed");
        assert!(summary["screenshot"].is_null());
    }
    let short = data
        .lines()
        .filter(|l| !l.contains("frame\""))
        .collect::<Vec<_>>()
        .join("\n");
    let too_few = run(&db, &agent, &short, 0).await?;
    assert!(too_few.reason.unwrap().contains("max_frame_ms"));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM green")
        .fetch_one(&db.pool)
        .await?;
    assert_eq!(count, 0);
    db.pool.close().await;
    Ok(())
}

#[tokio::test]
async fn gates_and_baseline_persist_for_the_exact_attempt() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path()).await?;
    let agent = db
        .register(&db.issue().await?.token)
        .await?
        .unwrap()
        .agent_id;
    db.report(&agent, Some(&Capabilities::default())).await?;
    let data = events();
    let first = run(&db, &agent, &data, 0).await?;
    assert_eq!(
        first.status,
        smelter_protocol::Status::Succeeded,
        "{:?}",
        first.reason
    );
    let snapshot = report(&db, &first).await?;
    assert!(snapshot["baseline"].is_null());
    assert_eq!(snapshot["build"]["sha256"], digest("build"));
    let bad = run(
        &db,
        &agent,
        &data.replace(&digest("build"), &digest("wrong")),
        2,
    )
    .await?;
    assert_eq!(bad.reason.as_deref(), Some(INVALID));
    assert!(report(&db, &bad).await?.is_null());
    let budget = data.replace("4.0", "1.0");
    let other = run(&db, &agent, &budget.replace("RTX", "other"), 200).await?;
    let foreign = report(&db, &other).await?;
    assert_eq!(foreign["verdict"], "passed");
    assert!(
        foreign["comparison_reason"]
            .as_str()
            .unwrap()
            .contains("GPU")
    );
    assert!(foreign["visual"].is_null() && foreign["performance"]["delta_ms"].is_null());
    let regression = run(
        &db,
        &agent,
        &budget.replace("\"max_bytes\":10", "\"max_bytes\":2"),
        50,
    )
    .await?;
    assert_eq!(regression.status, smelter_protocol::Status::Failed);
    let report1 = report(&db, &regression).await?;
    assert_eq!(report1["baseline"]["run_id"], first.run_id);
    assert_eq!(report1["visual"]["diff"], 0.5);
    assert_eq!(report1["violations"].as_array().unwrap().len(), 3);
    let short = run(
        &db,
        &agent,
        &data.replace("\"warmup\":5", "\"warmup\":0"),
        10,
    )
    .await?;
    assert_eq!(short.status, smelter_protocol::Status::Failed);
    let repeated = run(&db, &agent, &data, 2).await?;
    assert_eq!(repeated.status, smelter_protocol::Status::Succeeded);
    assert_eq!(
        report(&db, &repeated).await?["baseline"]["run_id"],
        first.run_id
    );
    db.pool.close().await;
    let db = Store::open(dir.path()).await?;
    assert_eq!(report(&db, &first).await?, snapshot);
    assert_eq!(report(&db, &regression).await?, report1);
    db.pool.close().await;
    Ok(())
}
