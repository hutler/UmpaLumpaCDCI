//! One installed UBT invocation, no shell, user XML, shared CAS or UAT rerun.
use crate::accelerator::ProfileHint;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use smelter_protocol::Acceleration;
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::Read,
    path::{Path, PathBuf},
};
use tempfile::{TempDir, TempPath};
use tokio::process::Command;

pub(crate) const VERSION: &str = "1";
const UBT: &str = "Binaries/DotNET/UnrealBuildTool/UnrealBuildTool.dll";
const DOTNET: &str = "Binaries/ThirdParty/DotNet/10.0/win-x64/dotnet.exe";
const UBA: &str = "Binaries/Win64/UnrealBuildAccelerator/x64";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    engine_root: PathBuf,
    engine_build: String,
    horde: Option<Horde>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Horde {
    url: String,
    cluster: String,
    pool: String,
    token_file: PathBuf,
    max_workers: u16,
}

fn regular(path: &Path) -> Result<fs::Metadata> {
    let meta = path.symlink_metadata()?;
    ensure!(!meta.is_symlink(), "linked UBA path");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(meta.file_attributes() & 0x400 == 0, "UBA reparse point");
    }
    Ok(meta)
}

fn unlinked(path: &Path) -> Result<()> {
    for parent in path.ancestors() {
        regular(parent)?;
    }
    Ok(())
}

fn read_text(path: &Path, limit: u64) -> Result<String> {
    let meta = regular(path)?;
    ensure!(meta.is_file() && meta.len() <= limit, "invalid UBA file");
    let mut text = String::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_string(&mut text)?;
    ensure!(
        (text.len() as u64) <= limit && !text.contains('\0'),
        "invalid UBA file"
    );
    Ok(text)
}

impl Horde {
    fn validate(&self) -> Result<()> {
        let url = url::Url::parse(&self.url)?;
        // Both pinned UBT versions lowercase the *entire* URL and trim trailing
        // slashes. Disallow ambiguous paths, credentials and normalization.
        ensure!(
            url.scheme() == "https"
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.as_str().trim_end_matches('/') == self.url
                && self.url == self.url.to_ascii_lowercase()
                && url
                    .path()
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"/_-.".contains(&c)),
            "invalid Horde endpoint"
        );
        for name in [&self.cluster, &self.pool] {
            ensure!(
                (1..=128).contains(&name.len())
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)),
                "invalid Horde selection"
            );
        }
        ensure!(
            self.cluster != "_auto"
                && (1..=128).contains(&self.max_workers)
                && self.token_file.is_absolute(),
            "invalid Horde profile"
        );
        Ok(())
    }

    fn token(&self) -> Result<String> {
        unlinked(&self.token_file)?;
        let raw = read_text(&self.token_file, 16384)?;
        let token = raw.trim_end_matches(['\r', '\n']);
        ensure!(
            !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
            "invalid Horde token"
        );
        Ok(token.to_owned())
    }

    fn private_cache(&self, cwd: &Path) -> Result<TempPath> {
        use std::io::Write;
        let parent = self
            .token_file
            .parent()
            .context("missing credential directory")?;
        let credentials = parent.canonicalize()?;
        let work = cwd.canonicalize()?;
        ensure!(
            !credentials.starts_with(&work) && !work.starts_with(&credentials),
            "overlapping credential directory"
        );
        let token = self.token()?;
        // Inherit the dedicated credential directory's ACL, never a project
        // ACL. UBT snapshots even "private" environment variables in Makefile.bin.
        // .NET BinaryReader strings use a 7-bit UTF-8 byte length.
        fn string(bytes: &mut Vec<u8>, value: &str) {
            let mut size = value.len();
            while size >= 128 {
                bytes.push((size as u8) | 128);
                size >>= 7;
            }
            bytes.push(size as u8);
            bytes.extend_from_slice(value.as_bytes());
        }
        let mut file = tempfile::Builder::new()
            .prefix(".smelter-uba-")
            .suffix(".bin")
            .tempfile_in(parent)?;
        // XmlConfigData serialization v2, zero XML inputs and exactly one
        // type containing one string. The last field identifies its source.
        let mut bytes = vec![2, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0];
        string(&mut bytes, "UnrealBuildAcceleratorHordeConfig");
        bytes.extend_from_slice(&1u32.to_le_bytes());
        string(&mut bytes, "HordeToken");
        string(&mut bytes, &token);
        string(
            &mut bytes,
            file.path().to_str().context("invalid credential path")?,
        );
        file.write_all(&bytes)?;
        Ok(file.into_temp_path())
    }
}

fn check_ini(root: &Path, depth: usize) -> Result<()> {
    ensure!(depth < 16, "UBA config tree too deep");
    if !root.try_exists()? {
        return Ok(());
    }
    if depth == 0 {
        unlinked(root)?;
    }
    ensure!(regular(root)?.is_dir(), "invalid UBA config directory");
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if regular(&path)?.is_dir() {
            check_ini(&path, depth + 1)?;
        } else if path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("ini"))
        {
            for line in read_text(&path, 4 * 1024 * 1024)?.lines() {
                let key = line
                    .trim_start_matches('\u{feff}')
                    .trim_start()
                    .to_ascii_lowercase();
                ensure!(
                    !key.starts_with("[uba")
                        && !key.starts_with("[horde")
                        && !key.starts_with("[unrealbuildaccelerator"),
                    "conflicting UBA config"
                );
            }
        }
    }
    Ok(())
}

fn check_config(root: &Path) -> Result<()> {
    for sub in [
        "",
        "Restricted/NotForLicensees",
        "Restricted/NoRedist",
        "Restricted/LimitedAccess",
    ] {
        let base = root.join(sub);
        check_ini(&base.join("Config"), 0)?;
        check_ini(&base.join("Platforms/Windows/Config"), 0)?;
    }
    Ok(())
}

fn appdata() -> Result<PathBuf> {
    let dir = PathBuf::from(env::var_os("LOCALAPPDATA").context("missing local profile")?);
    ensure!(
        dir.is_absolute() && regular(&dir)?.is_dir(),
        "invalid local profile"
    );
    Ok(dir)
}

// UBT uses Environment.GetFolderPath, which can differ from environment
// variables on Windows (redirected Documents, services, custom launchers).
#[cfg(windows)]
fn settings_dirs(local: &Path) -> Result<[PathBuf; 3]> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, ptr::null_mut};
    use windows_sys::Win32::UI::Shell::{
        CSIDL_COMMON_APPDATA, CSIDL_LOCAL_APPDATA, CSIDL_PERSONAL, SHGetFolderPathW,
    };
    fn folder(id: u32) -> Result<PathBuf> {
        let mut path = [0u16; 260];
        // SAFETY: path has the MAX_PATH capacity required by SHGetFolderPathW.
        // Neither the current process nor the caller provides a custom token.
        let result =
            unsafe { SHGetFolderPathW(null_mut(), id as i32, null_mut(), 0, path.as_mut_ptr()) };
        ensure!(result == 0, "missing UBT settings directory");
        let length = path
            .iter()
            .position(|ch| *ch == 0)
            .context("invalid settings path")?;
        Ok(PathBuf::from(OsString::from_wide(&path[..length])))
    }
    let profile = folder(CSIDL_LOCAL_APPDATA)?;
    ensure!(
        profile.canonicalize()? == local.canonicalize()?,
        "ambiguous UBT profile"
    );
    Ok([
        profile,
        folder(CSIDL_PERSONAL)?,
        folder(CSIDL_COMMON_APPDATA)?.join("Epic"),
    ])
}

#[cfg(not(windows))]
fn settings_dirs(_: &Path) -> Result<[PathBuf; 3]> {
    anyhow::bail!("UBA requires Win64")
}

fn check_engine(config: &Config) -> Result<bool> {
    ensure!(config.engine_root.is_absolute(), "missing engine path");
    let engine = config.engine_root.join("Engine");
    let file = read_text(&engine.join("Build/Build.version"), 16384)?;
    let v: serde_json::Value = serde_json::from_str(file.trim_start_matches('\u{feff}'))?;
    let build = format!(
        "{}.{}.{}-{}",
        v["MajorVersion"], v["MinorVersion"], v["PatchVersion"], v["Changelist"]
    );
    ensure!(
        build == config.engine_build
            && matches!(build.as_str(), "5.8.4-58902052" | "5.9.0-61469031"),
        ProfileHint(
            "unsupported or mismatched UE build; compare engine_build with Engine/Build/Build.version"
        )
    );
    for item in ["Build/InstalledBuild.txt", DOTNET, UBT] {
        ensure!(
            regular(&engine.join(item))?.is_file(),
            "missing installed UBT"
        );
    }
    let uba = engine.join(UBA);
    ensure!(
        regular(&uba.join("UbaHost.dll"))?.is_file(),
        "missing UBA library"
    );
    if let Some(horde) = &config.horde {
        horde.validate()?;
        horde.token()?;
        // The build host needs to stage the remote helper. Only a missing
        // helper permits a local fallback. Invalid admin policy never does.
        if !uba.join("UbaAgent.exe").try_exists()? {
            return Ok(false);
        }
        ensure!(
            regular(&uba.join("UbaAgent.exe"))?.is_file(),
            "invalid helper"
        );
    }
    Ok(true)
}

pub(crate) fn probe(config: &Config) -> Result<bool> {
    ensure!(
        cfg!(all(windows, target_arch = "x86_64")),
        ProfileHint("UBA requires Win64")
    );
    let local = appdata()?;
    ensure!(
        !local.join("AutomationTool/Saved/Logs").try_exists()?,
        ProfileHint("UBT trace directory in use; check the dedicated Windows account")
    );
    check_engine(config)
}

// UBT always uses a fixed trace in its build-account profile, even with -Log.
// Own an initially absent Logs directory, never rotate existing logs. Remove
// only the known trace and empty directories this session created.
struct Trace {
    logs: PathBuf,
    created: Vec<PathBuf>,
}

impl Trace {
    fn reserve(local: &Path) -> Result<Self> {
        unlinked(local)?;
        let logs = local.join("AutomationTool/Saved/Logs");
        let mut trace = Self {
            logs,
            created: Vec::new(),
        };
        for dir in [
            local.join("AutomationTool"),
            local.join("AutomationTool/Saved"),
            trace.logs.clone(),
        ] {
            if dir != trace.logs && dir.try_exists()? {
                ensure!(regular(&dir)?.is_dir(), "invalid UBT trace directory");
            } else {
                fs::create_dir(&dir)?;
                trace.created.push(dir);
            }
        }
        Ok(trace)
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        if self.created.last() == Some(&self.logs) {
            release(&self.logs, |dir| fs::remove_file(dir.join("Trace.uba")));
        }
        for path in self.created.iter().rev() {
            release(path, |path| fs::remove_dir(path));
        }
    }
}

// A terminated Windows job can still have open file handles briefly.
fn release(path: &Path, remove: impl Fn(&Path) -> std::io::Result<()>) {
    for attempt in 0..4 {
        if !path.exists() {
            return;
        }
        if unlinked(path).is_err() {
            break;
        }
        match remove(path) {
            Ok(()) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) if attempt < 3 => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(_) => break,
        }
    }
    eprintln!("UBA cleanup incomplete. Check the dedicated build account.");
}

pub(crate) struct Session {
    pub(crate) argv: Vec<String>,
    temp: TempDir,
    _trace: Trace,
    auth: Option<TempPath>,
    events: Events,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(cache) = &mut self.auth {
            cache.disable_cleanup(true);
            release(cache, |path| fs::remove_file(path));
        }
        self.temp.disable_cleanup(true);
        release(self.temp.path(), |path| fs::remove_dir_all(path));
    }
}

pub(crate) fn prepare(
    config: &Config,
    argv: &[String],
    cwd: &Path,
    fallback: bool,
) -> Result<Session> {
    smelter_protocol::uba::validate(argv)?;
    ensure!(probe(config)? != fallback, "UBA readiness changed");
    let local = appdata()?;
    let settings = settings_dirs(&local).context(ProfileHint(
        "check Windows user folders and LOCALAPPDATA before starting UBT",
    ))?;
    invocation(config, argv, cwd, fallback, &settings)
}

fn invocation(
    config: &Config,
    argv: &[String],
    cwd: &Path,
    fallback: bool,
    settings: &[PathBuf; 3],
) -> Result<Session> {
    let engine = config.engine_root.join("Engine");
    check_config(&engine)?;
    let mut project = cwd.to_owned();
    for component in argv[4]["-Project=".len()..].split('/') {
        project.push(component);
        regular(&project)?;
    }
    ensure!(
        project.is_file() && project.canonicalize()?.starts_with(cwd.canonicalize()?),
        "invalid UBT project"
    );
    let root = project.parent().context("missing project directory")?;
    check_config(root)?;
    for folder in [
        "Saved/UnrealBuildTool/BuildConfiguration.xml",
        "Config/UnrealBuildTool/BuildConfiguration.xml",
    ] {
        ensure!(!root.join(folder).try_exists()?, "conflicting project XML");
    }
    for base in settings {
        for sub in ["Unreal Engine/Engine/Config", "UnrealEngine/Engine/Config"] {
            check_ini(&base.join(sub), 0)?;
        }
    }
    let temp = tempfile::Builder::new().prefix("uba-").tempdir_in(cwd)?;
    let dir = temp.path();
    let mut args = vec![
        engine.join(DOTNET).display().to_string(),
        engine.join(UBT).display().to_string(),
    ];
    args.extend_from_slice(&argv[1..4]);
    args.extend([
        format!("-Project={}", project.display()),
        format!("-Log={}", dir.join("build.log").display()),
        format!("-UBARootDir={}", dir.join("uba").display()),
    ]);
    args.extend(["-NoXGE", "-NoSNDBS", "-NoFASTBuild", "-nocache", "-UBA"].map(String::from));
    let auth = if let Some(horde) = config.horde.as_ref().filter(|_| !fallback) {
        let cache = horde.private_cache(cwd)?;
        args.extend([
            format!("-XmlConfigCache={}", cache.display()),
            "-NoUBTMakefiles".into(),
            format!("-UBAHorde={}", horde.url),
            format!("-UBAHordeCluster={}", horde.cluster),
            format!("-UBAHordePool={}", horde.pool),
            format!("-UBAHordeMaxWorkers={}", horde.max_workers),
        ]);
        Some(cache)
    } else {
        // XmlConfigData v2 with no XML inputs or overrides. Skip default
        // user/engine configuration discovery and automatic XML creation.
        fs::write(dir.join("config.bin"), [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])?;
        args.push(format!(
            "-XmlConfigCache={}",
            dir.join("config.bin").display()
        ));
        args.extend(["-UBADisableHorde".into(), "-UBADisableRemote".into()]);
        None
    };
    Ok(Session {
        argv: args,
        temp,
        _trace: Trace::reserve(&settings[0])?,
        auth,
        events: Events::default(),
    })
}

impl Session {
    pub(crate) fn configure(&self, command: &mut Command) {
        command.env_clear();
        for name in [
            "SystemRoot",
            "ProgramData",
            "USERPROFILE",
            "LOCALAPPDATA",
            "APPDATA",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramW6432",
            "COMSPEC",
            "WINDIR",
            "PATH",
            "PATHEXT",
            "NUMBER_OF_PROCESSORS",
            "PROCESSOR_ARCHITECTURE",
            "COMPUTERNAME",
            "USERNAME",
            "USERDOMAIN",
        ] {
            if let Some(value) = env::var_os(name) {
                command.env(name, value);
            }
        }
        let dir = self.temp.path();
        command
            .env("TEMP", dir)
            .env("TMP", dir)
            .env("DOTNET_CLI_HOME", dir)
            .env("DOTNET_CLI_TELEMETRY_OPTOUT", "1")
            .env("IsBuildMachine", "1");
    }

    pub(crate) fn observe(&mut self, line: &str) -> Option<String> {
        self.events.observe(line)
    }

    pub(crate) fn finish(&mut self, success: bool) -> Acceleration {
        self.events.finish(success)
    }
}

#[derive(Default)]
struct Events {
    actions: HashMap<u32, (String, Kind)>,
    retried: HashSet<String>,
    total: Option<u32>,
    seen: HashSet<u32>,
    complete: bool,
    invalid: bool,
    noop: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Local,
    Remote,
    Cache,
}

impl Events {
    fn observe(&mut self, line: &str) -> Option<String> {
        if line.starts_with("Received HTTP 401 from ")
            || line.starts_with("Received HTTP 403 from ")
        {
            return Some("Horde authentication or authorization denied".into());
        }
        if line == "Target is up to date" {
            self.noop = true;
            return Some("UBT target up to date".into());
        }
        if line == "Result: Succeeded" {
            self.complete = true;
            return Some("UBT succeeded".into());
        }
        if line.starts_with("Result: Failed") {
            return Some("UBT failed".into());
        }
        if let Some((file, _)) = line
            .strip_prefix("Compile [x64] ")
            .and_then(|s| s.split_once(" [RemoteExecutor: "))
            && line.ends_with("This action will retry locally")
        {
            if file.len() > 512 || self.retried.len() >= 32768 {
                self.invalid = true;
                return None;
            }
            return self
                .retried
                .insert(file.to_owned())
                .then(|| "UBA compile retrying locally".into());
        }
        let (index, action) = line.strip_prefix('[')?.split_once("] ")?;
        let (id, total) = index.split_once('/')?;
        let (id, total) = (id.trim().parse::<u32>().ok()?, total.parse::<u32>().ok()?);
        if id == 0
            || id > total
            || total > 32768
            || self.total.replace(total).is_some_and(|n| n != total)
        {
            self.invalid = true;
            return None;
        }
        self.seen.insert(id);
        let action = if action.starts_with("(Wall: ") {
            action.split_once(") ")?.1
        } else {
            action
        };
        let Some(label) = action.strip_prefix("Compile [x64] ") else {
            if action.starts_with("Compile ") && !action.starts_with("Compile Resource ") {
                self.invalid = true;
            }
            return None;
        };
        let (file, kind) = if let Some((name, host)) = label.split_once(" [RemoteExecutor: ") {
            if !host.ends_with(']') || host.len() < 2 || host.contains("retry locally") {
                self.invalid = true;
                return None;
            }
            (name, Kind::Remote)
        } else if let Some(name) = label.strip_suffix(" [Cache]") {
            (name, Kind::Cache)
        } else {
            (label.strip_suffix(" [NoUba]").unwrap_or(label), Kind::Local)
        };
        if file.is_empty() || file.len() > 512 || file.contains(['[', ']']) {
            self.invalid = true;
            return None;
        }
        if let Some(previous) = self.actions.get(&id) {
            self.invalid |= previous.0 != file || previous.1 != kind;
            return None;
        }
        self.actions.insert(id, (file.to_owned(), kind));
        Some(format!("UBT Compile [x64] {id}/{total}"))
    }

    fn finish(&self, success: bool) -> Acceleration {
        let unknown = Acceleration {
            incomplete: true,
            ..Default::default()
        };
        let mut pending = self.retried.clone();
        for (file, kind) in self.actions.values() {
            if self.retried.contains(file) && (*kind != Kind::Local || !pending.remove(file)) {
                return unknown;
            }
        }
        if !success
            || !self.complete
            || self.invalid
            || self.total.unwrap_or(0) as usize != self.seen.len()
            || self.noop != self.actions.is_empty()
            || !pending.is_empty()
        {
            return unknown;
        }
        let count = |kind| Some(self.actions.values().filter(|(_, k)| *k == kind).count() as u64);
        Acceleration {
            local: count(Kind::Local),
            remote: count(Kind::Remote),
            cached: count(Kind::Cache),
            retried: Some(self.retried.len() as u64),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(lines: &[&str], success: bool) -> Acceleration {
        let mut events = Events::default();
        for line in lines {
            if let Some(text) = events.observe(line) {
                assert!(!text.contains("private"));
            }
        }
        events.finish(success)
    }

    #[test]
    fn compile_counts_follow_completed_actions_not_banner_or_repeated_summary() {
        let result = report(
            &[
                "Using Unreal Build Accelerator local executor to run 5 action(s)",
                "[1/5] (Wall: 0.21s CPU: 0.03s Mem: 19.07 MB) Compile [x64] PartA.cpp [NoUba]",
                "[2/5] Compile [x64] PartB.cpp [RemoteExecutor: private]",
                "[2/5] Compile [x64] PartB.cpp [RemoteExecutor: private]",
                "Compile [x64] PartC.cpp [RemoteExecutor: private]: Exited with error code 9 (error). This action will retry locally",
                "[3/5] Compile [x64] PartC.cpp",
                "[4/5] Compile [x64] Probe.cpp [Cache]",
                "[5/5] Link [x64] Probe.exe",
                "Compile [x64] Probe.cpp [ Wall Time 1.12s / CPU Time 1.11s / Mem 155.16 MB ]",
                "Result: Succeeded",
            ],
            true,
        );
        assert_eq!(
            (result.local, result.remote, result.retried, result.cached),
            (Some(2), Some(1), Some(1), Some(1))
        );
        assert!(!result.incomplete);
        let noop = report(&["Target is up to date", "Result: Succeeded"], true);
        assert_eq!((noop.local, noop.remote), (Some(0), Some(0)));
        assert!(!noop.incomplete);
    }

    #[test]
    fn gaps_failures_and_unresolved_retries_never_credit_remote_work() {
        let retry = "Compile [x64] X.cpp [RemoteExecutor: private]: Exited with error code 9 with no output. This action will retry locally";
        let remote = "[1/1] Compile [x64] X.cpp [RemoteExecutor: private]";
        let done = "Result: Succeeded";
        for input in [
            vec!["[Worker0] Connected to private under lease abc", done],
            vec!["[2/2] Compile [x64] X.cpp [RemoteExecutor: private]", done],
            vec![retry, done],
            vec![remote, retry, done],
            vec![remote, "[1/1] Compile [x64] X.cpp", done],
            vec![remote],
            vec!["[1/1] Compile [x64] X.cpp [ChangedFormat]", done],
            vec![
                "[1/2] Compile [x64] X.cpp [RemoteExecutor: private]",
                retry,
                "[2/2] Compile [x64] X.cpp",
                done,
            ],
        ] {
            let result = report(&input, true);
            assert!(result.incomplete && result.remote.is_none());
        }
        assert!(report(&[remote, done], false).remote.is_none());
        let mut events = Events::default();
        assert_eq!(
            events
                .observe("Received HTTP 401 from https://private/token")
                .as_deref(),
            Some("Horde authentication or authorization denied")
        );
        assert_eq!(events.observe("Horde URL: private"), None);
    }

    #[test]
    fn private_invocation_isolates_credentials_rejects_conflicts_and_releases_resources()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let cwd = root.join("work");
        let project = cwd.join("src");
        let credentials = root.join("credentials");
        let settings = [root.join("local"), root.join("docs"), root.join("common")];
        for path in [&credentials, &project.join("Config"), &settings[0]] {
            fs::create_dir_all(path)?;
        }
        fs::write(project.join("Probe.uproject"), "{}")?;
        let secret = "private-canary".repeat(16);
        let token_file = credentials.join("auth");
        fs::write(&token_file, &secret)?;
        let config = Config {
            engine_root: root.join("ue"),
            engine_build: "5.8.4-58902052".into(),
            horde: Some(Horde {
                url: "https://horde.invalid:8443/native".into(),
                cluster: "default".into(),
                pool: "dev".into(),
                token_file: token_file.clone(),
                max_workers: 2,
            }),
        };
        let argv = [
            "ubt",
            "Probe",
            "Win64",
            "Development",
            "-Project=src/Probe.uproject",
        ]
        .map(String::from);
        let invoke = |fallback| invocation(&config, &argv, &cwd, fallback, &settings);
        let logs = settings[0].join("AutomationTool/Saved/Logs");
        let session = invoke(false)?;
        let folder = session.temp.path().to_owned();
        let cache = session.auth.as_ref().unwrap().to_path_buf();
        assert_eq!(cache.parent(), Some(credentials.as_path()));
        let bytes = fs::read(&cache)?;
        assert_eq!(&bytes[..12], &[2, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
        assert!(bytes.windows(secret.len()).any(|s| s == secret.as_bytes()));
        assert!(!session.argv.join(" ").contains(&secret));
        assert!(
            session
                .argv
                .contains(&"-UBAHorde=https://horde.invalid:8443/native".into())
        );
        assert!(session.argv.contains(&"-UBAHordePool=dev".into()));
        assert!(session.argv.contains(&"-UBAHordeCluster=default".into()));
        assert!(session.argv.contains(&"-UBAHordeMaxWorkers=2".into()));
        assert!(!session.argv.iter().any(|arg| arg.starts_with("-UBAForceRemote") || arg.starts_with("-UBAHordeToken=")));
        let mut command = Command::new("not-executed");
        command
            .env("UBT_EXTRA_ARGS", "-UBAForceRemote")
            .env("UE_HORDE_TOKEN", &secret);
        session.configure(&mut command);
        assert!(
            !command
                .as_std()
                .get_envs()
                .any(|(name, _)| name == "UBT_EXTRA_ARGS" || name == "UE_HORDE_TOKEN")
        );
        fs::write(logs.join("Trace.uba"), "data")?;
        assert!(invoke(false).is_err());
        assert_eq!(fs::read_to_string(logs.join("Trace.uba"))?, "data");
        drop(session);
        assert!(!cache.exists() && !folder.exists() && !logs.exists());
        assert_eq!(fs::read_to_string(token_file)?, secret);
        let session = invoke(true)?;
        assert!(session.auth.is_none() && session.argv.contains(&"-UBADisableRemote".into()));
        drop(session);
        fs::write(
            project.join("Config/DefaultEngine.ini"),
            "[UbaController]\n+BuildMachineProviders=Uba.Provider.Horde.Other",
        )?;
        assert!(invoke(false).is_err());
        assert_eq!(fs::read_dir(credentials)?.count(), 1);
        Ok(())
    }

    #[test]
    fn ambiguous_horde_urls_and_cluster_auto_selection_are_rejected() {
        let mut h = Horde {
            url: String::new(),
            cluster: "default".into(),
            pool: "dev".into(),
            token_file: std::env::temp_dir().join("not-opened"),
            max_workers: 1,
        };
        for url in [
            "http://host",
            "https://user:token@host",
            "https://host/caseSensitive",
            "https://host?key=value",
            "https://host/path/../alternate",
            "https://host/",
        ] {
            h.url = url.into();
            assert!(h.validate().is_err());
        }
        h.url = "https://host:8443/instance".into();
        assert!(h.validate().is_ok());
        h.cluster = "_auto".into();
        assert!(h.validate().is_err());
    }
}
