//! Native providers only. No configuration or secret is supplied by the plan.
use crate::{executor, uba};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use smelter_protocol::{
    ACCELERATOR_WIRE, Acceleration, AcceleratorMode, AcceleratorPin, AcceleratorProfile,
    AcceleratorSpec, Assignment, accelerator_project, validate_accelerator_sources,
};
use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    process::Command,
    sync::{Semaphore, mpsc},
};

pub(crate) const REGISTRY: &str = "accelerators.json";
const MAX_BYTES: u64 = 64 * 1024;
const MAX_PROFILES: usize = 8;
const MAX_PROJECTS: usize = 64;

// Only explicitly public diagnostics can cross the provider boundary. Never
// forward a source error: it may contain a private path, URL or credential.
#[derive(Debug)]
pub(crate) struct ProfileHint(pub &'static str);

impl std::fmt::Display for ProfileHint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

fn diagnostic(error: anyhow::Error, fallback: &'static str) -> anyhow::Error {
    let message = error
        .downcast_ref::<ProfileHint>()
        .map_or(fallback, |hint| hint.0);
    anyhow::anyhow!(message)
}

trait Provider: Serialize {
    type Session: Session;
    const VERSION: &'static str;
    /// False means the provider supports a safe local invocation here.
    /// Configuration and authorization errors must never enable fallback.
    fn probe(&self) -> Result<bool>;
    fn prepare(&self, argv: &[String], cwd: &Path, fallback: bool) -> Result<Self::Session>;
}

trait Session: Send {
    fn argv(&self) -> &[String];
    fn configure(&self, command: &mut Command);
    fn observe(&mut self, line: &str) -> Option<String>;
    fn finish(&mut self, success: bool) -> Acceleration;
}

impl Provider for uba::Config {
    type Session = uba::Session;
    const VERSION: &'static str = uba::VERSION;
    fn probe(&self) -> Result<bool> {
        uba::probe(self)
    }
    fn prepare(&self, argv: &[String], cwd: &Path, fallback: bool) -> Result<Self::Session> {
        uba::prepare(self, argv, cwd, fallback)
    }
}

impl Session for uba::Session {
    fn argv(&self) -> &[String] {
        &self.argv
    }
    fn configure(&self, command: &mut Command) {
        self.configure(command)
    }
    fn observe(&mut self, line: &str) -> Option<String> {
        self.observe(line)
    }
    fn finish(&mut self, success: bool) -> Acceleration {
        self.finish(success)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile<P = uba::Config> {
    provider: String,
    profile: String,
    projects: Vec<String>,
    config: P,
}

impl<P: Provider> Profile<P> {
    fn pin(&self) -> Result<AcceleratorPin> {
        let bytes = serde_json::to_vec(self)?;
        Ok(AcceleratorPin {
            wire: ACCELERATOR_WIRE,
            version: P::VERSION.into(),
            sha256: format!("{:x}", Sha256::digest(bytes)),
        })
    }

    fn advertise(&self) -> Result<AcceleratorProfile> {
        let ready = self
            .config
            .probe()
            .map_err(|error| diagnostic(error, "accelerator probe failed"))?;
        Ok(AcceleratorProfile {
            provider: self.provider.clone(),
            profile: self.profile.clone(),
            projects: self.projects.clone(),
            pin: self.pin()?,
            ready,
            measured_at_ms: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)?
                .as_millis()
                .try_into()?,
        })
    }

    fn authorize(&self, spec: &AcceleratorSpec, project: &str) -> Result<()> {
        ensure!(
            spec.provider == self.provider && spec.profile == self.profile,
            "accelerator profile revoked"
        );
        ensure!(
            self.projects.iter().any(|id| id == project),
            "accelerator project denied"
        );
        ensure!(
            spec.pin.as_ref() == Some(&self.pin()?),
            "accelerator profile changed"
        );
        Ok(())
    }

    fn prepare(
        &self,
        spec: &AcceleratorSpec,
        project: &str,
        argv: &[String],
        cwd: &Path,
    ) -> Result<(P::Session, bool)> {
        self.authorize(spec, project)?;
        let fallback = !self
            .config
            .probe()
            .map_err(|error| diagnostic(error, "accelerator probe failed"))?;
        ensure!(
            !fallback || spec.mode == AcceleratorMode::Prefer,
            "required accelerator unavailable"
        );
        let session = self
            .config
            .prepare(argv, cwd, fallback)
            .map_err(|error| diagnostic(error, "accelerator preparation failed"))?;
        Ok((session, fallback))
    }
}

fn registry(data: &Path) -> Result<Vec<Profile>> {
    let path = data.join(REGISTRY);
    let meta = match path.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => anyhow::bail!("accelerator registry inaccessible"),
    };
    ensure!(
        meta.is_file() && meta.len() <= MAX_BYTES,
        "invalid accelerator registry"
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "accelerator registry reparse point"
        );
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_BYTES,
        "accelerator registry too large"
    );
    let profiles: Vec<Profile> = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("invalid accelerator registry"))?;
    ensure!(
        profiles.len() <= MAX_PROFILES,
        "too many accelerator profiles"
    );
    let mut keys = HashSet::new();
    for entry in &profiles {
        AcceleratorSpec {
            provider: entry.provider.clone(),
            profile: entry.profile.clone(),
            mode: AcceleratorMode::Required,
            pin: Some(entry.pin()?),
        }
        .validate()?;
        ensure!(
            keys.insert((&entry.provider, &entry.profile)),
            "duplicate accelerator profile"
        );
        ensure!(
            (1..=MAX_PROJECTS).contains(&entry.projects.len())
                && entry.projects.iter().all(|id| id.len() == 64
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())),
            "invalid accelerator project list"
        );
    }
    Ok(profiles)
}

/// Bound filesystem work without occupying the single-threaded WebSocket reactor.
/// A blocked probe keeps its permit so no backlog of background calls can build up.
async fn bounded<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    static ONE: Semaphore = Semaphore::const_new(1);
    let permit = ONE.try_acquire().context("accelerator check busy")?;
    let task = tokio::task::spawn_blocking(move || {
        let _held = permit;
        f()
    });
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .context("accelerator check timed out")??
}

pub async fn profiles(data: PathBuf) -> Result<Vec<AcceleratorProfile>> {
    bounded(move || registry(&data)?.iter().map(Profile::advertise).collect()).await
}

/// One unavailable engine must not withdraw healthy profiles. The offline
/// command above stays strict so the operator still sees a failed check.
pub async fn available(data: PathBuf) -> Result<Vec<AcceleratorProfile>> {
    bounded(move || {
        let mut available = Vec::new();
        for profile in registry(&data)? {
            match profile.advertise() {
                Ok(record) => available.push(record),
                Err(_) => eprintln!("accelerator profile {} unavailable", profile.profile),
            }
        }
        Ok(available)
    })
    .await
}

/// The request pins a local administrator policy. Never hold a parsed config
/// across source sync, and never pass provider settings to the sync worker.
pub struct Request {
    spec: AcceleratorSpec,
    project: String,
    data: PathBuf,
}

impl Request {
    pub async fn check(data: &Path, job: &Assignment, argv: &[String]) -> Result<Option<Self>> {
        let Some(spec) = &job.accelerator else {
            return Ok(None);
        };
        ensure!(
            !job.isolated && job.step.is_none(),
            "accelerator requires trusted command"
        );
        validate_accelerator_sources(&job.sources)?;
        spec.validate()?;
        spec.pin.as_ref().context("missing accelerator pin")?;
        smelter_protocol::uba::validate_project(argv, &job.sources)?;
        let request = Self {
            spec: spec.clone(),
            project: accelerator_project(&job.sources),
            data: data.to_owned(),
        };
        bounded(move || {
            request
                .lookup()?
                .authorize(&request.spec, &request.project)?;
            Ok(Some(request))
        })
        .await
    }

    fn lookup(&self) -> Result<Profile> {
        registry(&self.data)?
            .into_iter()
            .find(|p| p.provider == self.spec.provider && p.profile == self.spec.profile)
            .context("accelerator profile revoked")
    }

    pub async fn run(
        self,
        argv: &[String],
        cwd: &Path,
        log: mpsc::Sender<String>,
        summary: &mut Acceleration,
    ) -> Result<Option<i32>> {
        let command = argv.to_vec();
        let path = cwd.to_owned();
        let (session, fallback) = bounded(move || {
            let prepared = self
                .lookup()?
                .prepare(&self.spec, &self.project, &command, &path)?;
            // Catch a revocation while preparing the local invocation.
            self.lookup()?.authorize(&self.spec, &self.project)?;
            Ok(prepared)
        })
        .await?;
        execute(session, fallback, cwd, log, summary).await
    }
}

struct Running<'a, S: Session> {
    session: S,
    summary: &'a mut Acceleration,
    start: Option<Instant>,
}

impl<S: Session> executor::Observer for Running<'_, S> {
    fn configure(&self, command: &mut Command) {
        self.session.configure(command)
    }
    fn started(&mut self) {
        self.start = Some(Instant::now());
        self.summary.started = true;
    }
    fn observe(&mut self, line: &str) -> Option<String> {
        self.session.observe(line)
    }
}

impl<S: Session> Drop for Running<'_, S> {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            self.summary.duration_ms = start.elapsed().as_millis() as u64;
        }
    }
}

async fn execute<S: Session>(
    session: S,
    fallback: bool,
    cwd: &Path,
    log: mpsc::Sender<String>,
    summary: &mut Acceleration,
) -> Result<Option<i32>> {
    let argv = session.argv().to_owned();
    let mut running = Running {
        session,
        summary,
        start: None,
    };
    running.summary.fallback = fallback;
    if fallback {
        log.send("Accelerator unavailable, using approved local execution.\n".into())
            .await
            .context("log consumer disconnected")?;
    }
    let (code, dropped) = executor::execute_inner(&argv, cwd, log, Some(&mut running))
        .await
        .map_err(|_| anyhow::anyhow!("accelerator execution failed"))?;
    let mut result = running.session.finish(code == Some(0));
    result.incomplete |= dropped;
    result.started = true;
    result.fallback = fallback;
    *running.summary = result;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::tests::fixture;
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::time::{sleep, timeout};

    #[derive(Serialize)]
    struct Fake {
        #[serde(skip)]
        ready: Option<bool>,
        #[serde(skip)]
        drops: Arc<AtomicUsize>,
        setting: String,
    }

    struct FakeSession {
        argv: Vec<String>,
        drops: Arc<AtomicUsize>,
        lines: usize,
    }

    impl Provider for Fake {
        type Session = FakeSession;
        const VERSION: &'static str = "1.0";
        fn probe(&self) -> Result<bool> {
            self.ready.context("probe-error-secret")
        }
        fn prepare(&self, argv: &[String], _: &Path, _: bool) -> Result<FakeSession> {
            let command = match argv.first().map(String::as_str) {
                Some("pause") => fixture("parent"),
                Some("fail") => fixture("nonzero"),
                _ => anyhow::bail!("fixture operands only"),
            };
            Ok(FakeSession {
                argv: command,
                drops: self.drops.clone(),
                lines: 0,
            })
        }
    }

    impl Session for FakeSession {
        fn argv(&self) -> &[String] {
            &self.argv
        }
        fn configure(&self, _: &mut Command) {}
        fn observe(&mut self, line: &str) -> Option<String> {
            if line.contains("token") || line.contains("child ready") {
                self.lines += 1;
                Some("observed".into())
            } else {
                None
            }
        }
        fn finish(&mut self, success: bool) -> Acceleration {
            assert!(!success);
            assert_eq!(self.lines, 2);
            Acceleration {
                incomplete: true,
                ..Default::default()
            }
        }
    }

    impl Drop for FakeSession {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn setup() -> (Profile<Fake>, AcceleratorSpec) {
        let p = Profile {
            provider: "test".into(),
            profile: "safe".into(),
            projects: vec!["project".into()],
            config: Fake {
                ready: Some(true),
                drops: Arc::default(),
                setting: "engine-private-path".into(),
            },
        };
        let spec = AcceleratorSpec {
            provider: p.provider.clone(),
            profile: p.profile.clone(),
            mode: AcceleratorMode::Required,
            pin: Some(p.pin().unwrap()),
        };
        (p, spec)
    }

    #[test]
    fn policy_changes_revoke_both_modes_without_leaking_configuration() -> Result<()> {
        let (mut p, mut spec) = setup();
        let ad = p.advertise()?;
        assert!(ad.ready && ad.measured_at_ms > 0);
        assert!(!serde_json::to_string(&ad)?.contains("engine-private-path"));
        let command = ["fail".into()];
        let cwd = Path::new(".");
        p.config.ready = Some(false);
        assert!(!p.advertise()?.ready);
        assert!(p.prepare(&spec, "project", &command, cwd).is_err());
        spec.mode = AcceleratorMode::Prefer;
        assert!(p.prepare(&spec, "other", &command, cwd).is_err());
        p.config.ready = None;
        let error = p
            .prepare(&spec, "project", &command, cwd)
            .err()
            .unwrap()
            .to_string();
        assert!(!error.contains("secret"));
        p.config.ready = Some(true);
        p.config.setting.push('x');
        assert!(p.prepare(&spec, "project", &command, cwd).is_err());
        spec.pin = Some(p.pin()?);
        spec.pin.as_mut().unwrap().wire += 1;
        assert!(p.prepare(&spec, "project", &command, cwd).is_err());
        assert_eq!(p.config.drops.load(Ordering::SeqCst), 0);
        Ok(())
    }

    #[test]
    fn registry_limits_and_no_synthetic_provider() -> Result<()> {
        let dir = tempfile::tempdir()?;
        assert!(registry(dir.path())?.is_empty());
        let file = dir.path().join(REGISTRY);
        let mut profile = json!({
            "provider":"uba","profile":"qa","projects":["a".repeat(64)],
            "config":{"engine_root":"C:/UE","engine_build":"5.8.4-58902052"}
        });
        fs::write(&file, json!([profile]).to_string())?;
        assert_eq!(registry(dir.path())?.len(), 1);
        fs::write(&file, json!([profile, profile]).to_string())?;
        assert!(registry(dir.path()).is_err());
        profile["provider"] = json!("test");
        fs::write(&file, json!([profile]).to_string())?;
        assert!(registry(dir.path()).is_err());
        fs::write(&file, vec![b' '; MAX_BYTES as usize + 1])?;
        assert!(registry(dir.path()).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn local_fallback_once_and_nonzero_exit_preserved() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut p, mut spec) = setup();
        p.config.ready = Some(false);
        spec.mode = AcceleratorMode::Prefer;
        let (session, fallback) = p.prepare(&spec, "project", &["fail".into()], dir.path())?;
        assert!(fallback);
        let (tx, mut rx) = mpsc::channel(16);
        let mut summary = Acceleration::default();
        let code = execute(session, fallback, dir.path(), tx, &mut summary).await?;
        assert_eq!(code, Some(42));
        assert!(summary.started && summary.fallback && summary.incomplete);
        assert!(summary.remote.is_none());
        let mut log = String::new();
        while let Some(text) = rx.recv().await {
            log.push_str(&text);
        }
        assert!(!log.contains("token"));
        assert_eq!(log.matches("observed").count(), 2);
        assert_eq!(p.config.drops.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[tokio::test]
    async fn cancellation_reaps_descendants_and_drops_session_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (p, spec) = setup();
        let (session, fallback) = p.prepare(&spec, "project", &["pause".into()], dir.path())?;
        assert!(!fallback);
        let (tx, mut rx) = mpsc::channel(16);
        let mut summary = Acceleration {
            incomplete: true,
            ..Default::default()
        };
        timeout(Duration::from_secs(10),async {
            tokio::select! {
                value = execute(session, fallback, dir.path(), tx, &mut summary) => panic!("early exit {value:?}"),
                ready = rx.recv() => assert_eq!(ready.as_deref(),Some("observed\n")),
            }
            let lock = fs::File::options().read(true).write(true).open(dir.path().join("child.lock"))?;
            while lock.try_lock().is_err() { sleep(Duration::from_millis(10)).await; }
            Ok::<_,anyhow::Error>(())
        }).await??;
        assert!(summary.started && !summary.fallback && summary.incomplete);
        assert_eq!(p.config.drops.load(Ordering::SeqCst), 1);
        Ok(())
    }
}
