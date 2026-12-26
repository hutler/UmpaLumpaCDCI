//! Offline CLI probe. These are empty path markers, never executed.
use anyhow::Result;
use serde_json::json;
use smelter_protocol::AcceleratorProfile;
use std::{fs, process::Command};

#[test]
fn local_profile_probe_is_bounded_and_does_not_disclose_settings() -> Result<()> {
    let data = tempfile::tempdir()?;
    let local = data.path().join("local");
    fs::create_dir(&local)?;
    let path = data.path().join("accelerators.json");
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_smelter-agent"))
            .env("LOCALAPPDATA", &local)
            .arg("--data-dir")
            .arg(data.path())
            .arg("--probe-accelerators")
            .output()
    };
    let missing = run()?;
    assert!(missing.status.success());
    assert!(serde_json::from_slice::<Vec<AcceleratorProfile>>(&missing.stdout)?.is_empty());
    fs::write(&path, "private-invalid-profile")?;
    let broken = run()?;
    assert!(!broken.status.success());
    assert!(!String::from_utf8_lossy(&broken.stderr).contains("private-invalid-profile"));

    let root = data.path().join("private-path");
    let engine = root.join("Engine");
    for file in [
        "Build/InstalledBuild.txt",
        "Binaries/DotNET/UnrealBuildTool/UnrealBuildTool.dll",
        "Binaries/ThirdParty/DotNet/10.0/win-x64/dotnet.exe",
        "Binaries/Win64/UnrealBuildAccelerator/x64/UbaHost.dll",
    ] {
        let marker = engine.join(file);
        fs::create_dir_all(marker.parent().unwrap())?;
        fs::write(marker, [])?;
    }
    fs::write(
        engine.join("Build/Build.version"),
        json!({
            "MajorVersion":5,"MinorVersion":8,"PatchVersion":4,"Changelist":58902052
        })
        .to_string(),
    )?;
    let mut profile = json!({
        "provider":"uba","profile":"qa","projects":["a".repeat(64)],
        "config":{"engine_root":root,"engine_build":"5.8.4-58902052"}
    });
    fs::write(&path, json!([profile]).to_string())?;
    let local_result = run()?;
    if !cfg!(all(windows, target_arch = "x86_64")) {
        assert!(!local_result.status.success());
        return Ok(());
    }
    assert!(local_result.status.success());
    let records: Vec<AcceleratorProfile> = serde_json::from_slice(&local_result.stdout)?;
    assert_eq!(records.len(), 1);
    assert!(records[0].ready);
    let mut wrong = profile.clone();
    wrong["config"]["engine_build"] = json!("5.9.0-61469031");
    fs::write(&path, json!([wrong]).to_string())?;
    let mismatch = run()?;
    assert!(!mismatch.status.success());
    let diagnostic = String::from_utf8_lossy(&mismatch.stderr);
    assert!(diagnostic.contains("Engine/Build/Build.version"));
    assert!(!diagnostic.contains("private-path"));
    let token = root.join("auth");
    fs::write(&token, "private-token")?;
    profile["config"]["horde"] = json!({
        "url":"https://example.invalid","cluster":"local","pool":"dev",
        "token_file":token,"max_workers":1
    });
    fs::write(&path, json!([profile]).to_string())?;
    let missing_helper = run()?;
    assert!(missing_helper.status.success());
    let changed: Vec<AcceleratorProfile> = serde_json::from_slice(&missing_helper.stdout)?;
    assert!(!changed[0].ready);
    assert_ne!(records[0].pin, changed[0].pin);
    for output in [
        local_result.stdout,
        local_result.stderr,
        missing_helper.stdout,
        missing_helper.stderr,
    ] {
        for secret in [
            "private-path",
            "private-token",
            "example.invalid",
            "token_file",
        ] {
            assert!(!String::from_utf8_lossy(&output).contains(secret));
        }
    }
    assert!(!data.path().join("work").exists());
    assert!(!data.path().join("agent.json").exists());
    let logs = local.join("AutomationTool/Saved/Logs");
    fs::create_dir_all(&logs)?;
    let trace = logs.join("Trace.uba");
    fs::write(&trace, "already-owned")?;
    let busy = run()?;
    assert!(!busy.status.success());
    assert!(String::from_utf8_lossy(&busy.stderr).contains("UBT trace directory in use"));
    assert_eq!(fs::read_to_string(trace)?, "already-owned");
    Ok(())
}
