use super::{Manifest, run::Outcome, validate_field};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use sysinfo::System;

const LIMIT: usize = 1 << 20;

pub fn require_fresh_outputs(dump_dir: Option<&str>) -> Result<()> {
    for name in [
        "game.jsonl",
        "junit.xml",
        "adapter.json",
        "frames.jsonl",
        "screen.png",
        "crash.dmp",
    ] {
        ensure!(
            matches!(fs::symlink_metadata(name), Err(e) if e.kind() == io::ErrorKind::NotFound),
            "expected fresh directory, found existing output {name}"
        );
    }
    if let Some(dir) = dump_dir {
        ensure!(find_dump(dir)?.is_none(), "prior minidump in dump_dir");
    }
    Ok(())
}

// Unreal writes Saved/Crashes/<crash-id>/*.dmp. Never guess which of
// several dumps belongs to this run, or follow a link outside the workspace.
fn find_dump(dir: &str) -> Result<Option<PathBuf>> {
    let root = std::env::current_dir()?.canonicalize()?;
    let mut path = root.clone();
    for part in dir.split('/') {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            metadata => ensure!(
                metadata?.is_dir() && path.canonicalize()?.starts_with(&root),
                "invalid dump_dir"
            ),
        }
    }
    let mut stack = vec![(path, 0)];
    let mut count = 0;
    let mut found = None;
    while let Some((path, level)) = stack.pop() {
        for entry in fs::read_dir(path)? {
            count += 1;
            ensure!(count <= 4096, "too many entries in dump_dir");
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() && level == 0 {
                ensure!(
                    path.canonicalize()?.starts_with(&root),
                    "invalid dump directory"
                );
                stack.push((path, level + 1));
            } else if kind.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("dmp"))
            {
                ensure!(
                    found.is_none() && path.canonicalize()?.starts_with(&root),
                    "multiple or invalid minidumps"
                );
                found = Some(path);
            }
        }
    }
    Ok(found)
}

pub fn collect_dump(dir: Option<&str>, outcome: &mut Outcome) -> Result<()> {
    if outcome.status == "timeout" {
        return Ok(());
    }
    if let Some(dir) = dir
        && let Some(path) = find_dump(dir)?
    {
        let mut source = File::open(path)?;
        let mut dest = File::create_new("crash.dmp")?;
        io::copy(&mut source, &mut dest)?;
    }
    if let Ok(data) = fs::symlink_metadata("crash.dmp") {
        ensure!(data.is_file() && data.len() > 0, "invalid crash.dmp");
        // A crash handler can translate an exception to a plain exit code.
        outcome.status = "crash";
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Adapter {
    gpu: String,
    driver: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Toolchain {
    compiler: String,
    sdk: String,
}

pub fn read_toolchain(plan: &mut Manifest) -> Result<()> {
    if let Some(path) = &plan.toolchain_file {
        let data = optional(path, 8192)?.context("missing toolchain_file")?;
        let info: Toolchain = serde_json::from_str(&data)?;
        validate_field(&info.compiler)?;
        validate_field(&info.sdk)?;
        plan.compiler = Some(info.compiler);
        plan.sdk = Some(info.sdk);
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    event: String,
    ms: f64,
}

fn optional(name: &str, limit: usize) -> Result<Option<String>> {
    match fs::symlink_metadata(name) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        data => ensure!(data?.is_file(), "not a regular file: {name}"),
    }
    let mut text = String::new();
    File::open(name)?
        .take(limit as u64 + 1)
        .read_to_string(&mut text)?;
    ensure!(text.len() <= limit, "{name} too large");
    Ok(Some(text))
}

fn adapter(plan: &Manifest, outcome: &Outcome) -> Result<Adapter> {
    if let Some(text) = optional("adapter.json", 8192)? {
        match serde_json::from_str::<Adapter>(&text) {
            Ok(adapter)
                if validate_field(&adapter.gpu).is_ok()
                    && validate_field(&adapter.driver).is_ok() =>
            {
                return Ok(adapter);
            }
            _ if outcome.passed() => anyhow::bail!("invalid adapter.json"),
            _ => eprintln!("smelter-game: incomplete adapter.json after failure"),
        }
    }
    Ok(Adapter {
        gpu: plan.gpu.as_deref().unwrap_or("unknown").to_owned(),
        driver: plan.driver.as_deref().unwrap_or("unknown").to_owned(),
    })
}

fn append(out: &mut Vec<u8>, event: Value) -> Result<()> {
    serde_json::to_writer(&mut *out, &event)?;
    out.push(b'\n');
    ensure!(out.len() <= LIMIT, "game.jsonl exceeds 1 MiB");
    Ok(())
}

fn frames(out: &mut Vec<u8>, raw: &str) -> Result<()> {
    for (i, line) in raw.lines().enumerate() {
        ensure!(
            i < 65_536 && line.len() <= 8192,
            "too many or oversized frame records"
        );
        let frame: Frame = serde_json::from_str(line)
            .with_context(|| format!("invalid frame at frames.jsonl line {}", i + 1))?;
        ensure!(
            frame.event == "frame" && frame.ms > 0. && frame.ms <= 86_400_000.,
            "invalid frame sample"
        );
        append(out, json!({"event": "frame", "ms": frame.ms}))?;
    }
    Ok(())
}

pub fn write(plan: &Manifest, hash: &str, outcome: &Outcome) -> Result<()> {
    let adapter = adapter(plan, outcome)?;
    let mut system = System::new();
    system.refresh_cpu_all();
    let cpu = system
        .cpus()
        .first()
        .map(|cpu| cpu.brand().trim())
        .filter(|name| !name.is_empty())
        .unwrap_or(std::env::consts::ARCH);
    let os = System::long_os_version().unwrap_or_else(|| std::env::consts::OS.to_owned());
    let mut report = vec![];
    append(
        &mut report,
        json!({
            "event":"build", "version":1, "package":plan.package, "sha256":hash,
            "engine":plan.engine, "compiler":plan.compiler, "sdk":plan.sdk,
            "os":os, "cpu":cpu, "gpu":adapter.gpu, "driver":adapter.driver,
        }),
    )?;
    append(
        &mut report,
        json!({
            "event":"scene", "scene":plan.scene, "camera":plan.camera,
            "time_ms":plan.time_ms, "seed":plan.seed, "settings":plan.settings, "warmup":plan.warmup,
        }),
    )?;
    // A killed process may leave a torn sample. Failed runs never supply a baseline.
    if outcome.passed()
        && let Some(data) = optional("frames.jsonl", LIMIT)?
    {
        frames(&mut report, &data)?;
    }
    let mut result = json!({"event":"result","status":outcome.status});
    if let Some(value) = plan.max_bytes {
        result["max_bytes"] = value.into();
    }
    if let Some(value) = plan.max_diff {
        result["max_diff"] = value.into();
    }
    if let Some(value) = plan.max_frame_ms {
        result["max_frame_ms"] = value.into();
    }
    append(&mut report, result)?;
    let failures = usize::from(!outcome.passed());
    let failure = if outcome.passed() {
        String::new()
    } else {
        format!(r#"<failure message="{}"/>"#, outcome.message)
    };
    writeln!(
        File::create_new("junit.xml")?,
        r#"<testsuite name="smelter-game" tests="1" failures="{failures}"><testcase name="game">{failure}</testcase></testsuite>"#
    )?;
    File::create_new("game.jsonl")?.write_all(&report)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_frame_events_enter_the_report() {
        for invalid in [
            r#"{"event":"frame","ms":0}"#,
            r#"{"event":"frame","ms":-1}"#,
            r#"{"event":"frame","ms":"bad"}"#,
            r#"{"event":"frame","ms":1,"secret":"unsafe"}"#,
            r#"{"event":"result","ms":1}"#,
            r#"{"event":"frame","ms":1"#,
        ] {
            assert!(frames(&mut vec![], invalid).is_err());
        }
        let mut bytes = vec![];
        frames(&mut bytes, "{\"event\":\"frame\", \"ms\":1.25}\r\n").unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "{\"event\":\"frame\",\"ms\":1.25}\n"
        );
    }
}
