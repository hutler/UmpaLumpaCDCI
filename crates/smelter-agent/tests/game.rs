//! Exercise the real supervisor and child executable in a fresh directory.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::Path,
    process::{Command, Output},
    time::{Duration, Instant},
};

#[test]
fn identifies_the_game_runner() {
    let output = Command::new(env!("CARGO_BIN_EXE_smelter-game"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        concat!("smelter-game ", env!("CARGO_PKG_VERSION"))
    );
}

fn fixture(name: &str) -> Value {
    json!([env::current_exe().unwrap(), "--ignored", "--exact", name])
}

fn plan() -> Value {
    json!({
        "assets": ["asset.bin", {"path":"asset.bin","sha256":format!("{:x}",Sha256::digest(b"asset"))}],
        "build": [fixture("build")],
        "shaders": [fixture("shaders")],
        "game": fixture("game"),
        "package": "game.bin", "engine": "test", "toolchain_file":"tools.json",
        "scene":"night","camera":"fixed","time_ms":42,"seed":7,"settings":"low","warmup":5
    })
}

fn run(dir: &Path, config: Value) -> Output {
    fs::write(dir.join("asset.bin"), "asset").unwrap();
    fs::write(dir.join("plan.json"), config.to_string()).unwrap();
    Command::new(env!("CARGO_BIN_EXE_smelter-game"))
        .current_dir(dir)
        .arg("plan.json")
        .env("GAME_TEST_CHILD", "1")
        .output()
        .unwrap()
}

#[test]
#[ignore = "fixture"]
fn build() {
    if env::var_os("GAME_TEST_CHILD").is_some() {
        fs::write("tools.json", r#"{"compiler":"C++ 1","sdk":"sdk 2"}"#).unwrap();
        fs::write("game.bin", "package").unwrap();
    }
}

#[test]
#[ignore = "fixture"]
fn shaders() {
    if env::var_os("GAME_TEST_CHILD").is_some() {
        assert!(Path::new("game.bin").exists());
        fs::write("shader.bin", "bytes").unwrap();
    }
}

#[test]
#[ignore = "fixture"]
fn game() {
    if env::var_os("GAME_TEST_CHILD").is_some() {
        assert_eq!(env::var("SMELTER_GAME_SEED").unwrap(), "7");
        assert!(Path::new("shader.bin").exists());
        fs::write("adapter.json", r#"{"gpu":"mock gpu","driver":"1"}"#).unwrap();
        fs::write("frames.jsonl", "{\"event\":\"frame\",\"ms\":1.25}\n").unwrap();
    }
}

#[test]
#[ignore = "fixture"]
fn handled_crash() {
    if env::var_os("GAME_TEST_CHILD").is_some() {
        fs::create_dir_all("Saved/Crashes/id").unwrap();
        fs::write("Saved/Crashes/id/minidump.dmp", b"MDMP test stub").unwrap();
        std::process::exit(11);
    }
}

#[test]
#[ignore = "fixture"]
fn parent() {
    if env::var_os("GAME_TEST_CHILD").is_some() {
        Command::new(env::current_exe().unwrap())
            .args(["--ignored", "--exact", "descendant"])
            .status()
            .unwrap();
    }
}

#[test]
#[ignore = "fixture"]
fn descendant() {
    if env::var_os("GAME_TEST_CHILD").is_some() {
        let lock = fs::File::create_new("child.lock").unwrap();
        lock.lock().unwrap();
        std::thread::sleep(Duration::from_secs(30));
    }
}

#[test]
fn rejects_stale_files_or_bad_assets() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut bad = plan();
    bad["assets"][1]["sha256"] = json!("invalid");
    assert!(!run(dir, bad).status.success());
    assert!(!dir.join("game.bin").exists());
    fs::write(dir.join("junit.xml"), "prior run").unwrap();
    assert!(!run(dir, plan()).status.success());
    assert_eq!(
        fs::read_to_string(dir.join("junit.xml")).unwrap(),
        "prior run"
    );
    assert!(!dir.join("game.jsonl").exists());
}

#[test]
fn game_reports_package_and_runtime_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let output = run(dir, plan());
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let events: Vec<Value> = fs::read_to_string(dir.join("game.jsonl"))
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(
        events[0]["sha256"],
        format!("{:x}", Sha256::digest(b"package"))
    );
    assert_eq!(events[0]["gpu"], "mock gpu");
    assert_eq!(events[0]["compiler"], "C++ 1");
    assert_eq!(events[1]["scene"], "night");
    assert_eq!(events[2]["ms"], 1.25);
    assert_eq!(events[3]["status"], "passed");
}

#[test]
fn collects_new_minidump_and_records_actual_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut crash = plan();
    crash["game"] = fixture("handled_crash");
    crash["dump_dir"] = json!("Saved/Crashes");
    assert!(!run(dir, crash).status.success());
    assert_eq!(fs::read(dir.join("crash.dmp")).unwrap(), b"MDMP test stub");
    assert!(
        fs::read_to_string(dir.join("junit.xml"))
            .unwrap()
            .contains("exit code 11")
    );
    assert!(
        fs::read_to_string(dir.join("game.jsonl"))
            .unwrap()
            .contains("\"crash\"")
    );
}

#[test]
fn kills_descendants_before_reporting_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut slow = plan();
    slow["game"] = fixture("parent");
    slow["timeout_secs"] = json!(2);
    let start = Instant::now();
    assert!(!run(dir, slow).status.success());
    assert!(start.elapsed() < Duration::from_secs(20));
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .open(dir.join("child.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(
        fs::read_to_string(dir.join("game.jsonl"))
            .unwrap()
            .contains("\"timeout\"")
    );
    assert!(
        fs::read_to_string(dir.join("junit.xml"))
            .unwrap()
            .contains("timeout after 2s")
    );
}
