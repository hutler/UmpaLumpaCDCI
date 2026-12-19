//! Locally approved, version-pinned extensions. No code is loaded from a job.
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Ord, PartialOrd)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub id: String,
    pub version: String,
    pub sha256: String,
    pub kind: String,
}

mod host;
mod worker;
use anyhow::{Context, Result, ensure};
pub use host::{Session, invoke, invoke_blocking, invoke_step};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::Path,
    sync::{
        LazyLock,
        atomic::{AtomicUsize, Ordering},
    },
};
pub use worker::{worker, worker_mode};

const FRAME: usize = 65536;
const REGISTRY_LIMIT: usize = 8 * 1024 * 1024;
static SCHEMA: LazyLock<jsonschema::Validator> = LazyLock::new(|| {
    let schema: Value = serde_json::from_str(include_str!(
        "../../../docs/extensions/v1/contract.schema.json"
    ))
    .unwrap();
    jsonschema::validator_for(&schema).expect("embedded wire schema")
});
fn validate(value: &Value) -> Result<()> {
    ensure!(
        SCHEMA.is_valid(value),
        "invalid extension manifest or wire v1 message"
    );
    Ok(())
}
impl Identity {
    pub fn validate(&self) -> Result<()> {
        static ID: LazyLock<jsonschema::Validator> = LazyLock::new(|| {
            let schema: Value = serde_json::from_str(include_str!(
                "../../../docs/extensions/v1/contract.schema.json"
            ))
            .unwrap();
            jsonschema::validator_for(&json!({"$defs":schema["$defs"],"$ref":"#/$defs/identity"}))
                .unwrap()
        });
        ensure!(ID.is_valid(&json!(self)), "invalid extension identity");
        Ok(())
    }
}
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    manifest_version: u16,
    identity: Identity,
    wire: Vec<u16>,
    actions: Vec<String>,
    permissions: Vec<String>,
}
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Package {
    manifest: Manifest,
    module: String,
}
impl Package {
    fn verify(&self) -> Result<()> {
        validate(&json!(self.manifest))?;
        ensure!(
            self.manifest.wire.contains(&1),
            "unsupported extension wire version"
        );
        ensure!(
            !self.module.is_empty()
                && self.module.len() <= FRAME
                && digest(&self.module) == self.manifest.identity.sha256,
            "extension module checksum mismatch"
        );
        Ok(())
    }
}
fn digest(data: &str) -> String {
    hex::encode(Sha256::digest(data.as_bytes()))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    enabled: bool,
    current: Package,
    // 1.1.0 rotated withdrawn packages into history. Its order cannot
    // establish a safe rollback target, but exact replay pins remain valid.
    #[serde(rename = "history")]
    archived: Vec<Package>,
    #[serde(default)]
    rollback: Vec<Package>,
}
impl Entry {
    fn versions(&self) -> impl Iterator<Item = &Package> {
        std::iter::once(&self.current)
            .chain(&self.rollback)
            .chain(&self.archived)
    }
    fn summary(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "identity": self.current.manifest.identity,
            "actions": self.current.manifest.actions,
            "permissions": self.current.manifest.permissions,
            "previous": self.rollback.iter().rev().map(|p| &p.manifest.identity).collect::<Vec<_>>(),
            "archived": self.archived.iter().map(|p| &p.manifest.identity).collect::<Vec<_>>()
        })
    }
}
type Registry = std::collections::BTreeMap<String, Entry>;

fn read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        "extension input must be a regular file"
    );
    let mut bytes = Vec::new();
    File::open(path)?
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "extension file too large");
    Ok(bytes)
}
static READS: AtomicUsize = AtomicUsize::new(0);

/// Process-local diagnostic for the offline check-projects benchmark.
pub fn registry_reads() -> usize {
    READS.load(Ordering::Relaxed)
}

/// One verified generation. Keep it only for a single operation. In particular
/// never reuse a planning snapshot when executing a module or admitting a retry.
pub struct Snapshot {
    entries: Registry,
    revision: String,
}

impl Snapshot {
    pub fn load(data: &Path) -> Result<Self> {
        Self::changed(data, None)?.context("missing registry snapshot")
    }

    /// Compare content rather than timestamp or size. The CLI writes by
    /// atomic replacement so the digest and parsed bytes refer to the same file.
    pub fn changed(data: &Path, previous: Option<&str>) -> Result<Option<Self>> {
        let path = data.join("extensions.json");
        let bytes = if path.try_exists()? {
            READS.fetch_add(1, Ordering::Relaxed);
            read(&path, REGISTRY_LIMIT)?
        } else {
            b"{}".to_vec()
        };
        let revision = hex::encode(Sha256::digest(&bytes));
        if previous == Some(&revision) {
            return Ok(None);
        }
        let reg: Registry = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("invalid extension registry"))?;
        for (id, entry) in &reg {
            let mut versions = std::collections::HashSet::new();
            for p in entry.versions() {
                p.verify()?;
                let pin = &p.manifest.identity;
                ensure!(
                    &pin.id == id
                        && pin.kind == entry.current.manifest.identity.kind
                        && versions.insert(&pin.version),
                    "inconsistent extension registry"
                );
            }
        }
        Ok(Some(Self {
            entries: reg,
            revision,
        }))
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }
    pub fn list(&self) -> Vec<Value> {
        self.entries.values().map(Entry::summary).collect()
    }
    pub fn available(&self) -> Vec<Identity> {
        self.entries
            .values()
            .filter(|e| e.enabled)
            .flat_map(Entry::versions)
            .map(|p| p.manifest.identity.clone())
            .collect()
    }
    pub fn active(&self, id: &str, kind: &str) -> Result<Identity> {
        let entry = self.entries.get(id).context("extension not registered")?;
        ensure!(
            entry.enabled && entry.current.manifest.identity.kind == kind,
            "extension disabled or wrong kind"
        );
        Ok(entry.current.manifest.identity.clone())
    }
    pub fn check(&self, pin: &Identity, action: &str) -> Result<()> {
        self.package(pin, action).map(drop)
    }
    fn package(&self, pin: &Identity, action: &str) -> Result<&Package> {
        pin.validate()?;
        let p = self
            .entries
            .get(&pin.id)
            .filter(|e| e.enabled)
            .into_iter()
            .flat_map(Entry::versions)
            .find(|p| &p.manifest.identity == pin)
            .context("pinned extension missing or disabled")?;
        ensure!(
            p.manifest.actions.iter().any(|a| a == action),
            "unsupported extension action"
        );
        Ok(p)
    }
}
pub fn list(data: &Path) -> Result<Vec<Value>> {
    Ok(Snapshot::load(data)?.list())
}
pub fn available(data: &Path) -> Result<Vec<Identity>> {
    Ok(Snapshot::load(data)?.available())
}
pub fn active(data: &Path, id: &str, kind: &str) -> Result<Identity> {
    Snapshot::load(data)?.active(id, kind)
}
fn package(data: &Path, pin: &Identity, action: &str) -> Result<Package> {
    Snapshot::load(data)?.package(pin, action).cloned()
}
pub fn check(data: &Path, pin: &Identity, action: &str) -> Result<()> {
    Snapshot::load(data)?.check(pin, action)
}
fn registry_lock_file(data: &Path) -> Result<File> {
    fs::create_dir_all(data)?;
    Ok(File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(data.join("extensions.lock"))?)
}
/// Hold while verifying a frozen plan and committing it to the queue.
pub fn lock_registry(data: &Path) -> Result<File> {
    let lock = registry_lock_file(data)?;
    lock.try_lock_shared().context("extension registry busy")?;
    Ok(lock)
}
fn change(data: &Path, update: impl FnOnce(&mut Registry) -> Result<Value>) -> Result<Value> {
    let lock = registry_lock_file(data)?;
    lock.try_lock().context("extension registry busy")?;
    let mut reg = Snapshot::load(data)?.entries;
    let value = update(&mut reg)?;
    let bytes = serde_json::to_vec(&reg)?;
    ensure!(bytes.len() <= REGISTRY_LIMIT, "extension registry full");
    let mut tmp = tempfile::NamedTempFile::new_in(data)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(data.join("extensions.json"))?;
    #[cfg(unix)]
    File::open(data)?.sync_all()?;
    Ok(value)
}
pub async fn install(
    data: &Path,
    manifest: &Path,
    module: &Path,
    expected: &str,
    update: bool,
) -> Result<Value> {
    let pkg = Package {
        manifest: serde_json::from_slice(&read(manifest, FRAME)?)
            .map_err(|_| anyhow::anyhow!("invalid extension manifest"))?,
        module: String::from_utf8(read(module, FRAME)?)?,
    };
    pkg.verify()?;
    ensure!(
        expected == pkg.manifest.identity.sha256,
        "expected extension checksum mismatch"
    );
    host::probe(&pkg).await?;
    change(data, |reg| {
        let id = pkg.manifest.identity.id.clone();
        if update {
            let e = reg.get_mut(&id).context("install extension first")?;
            let pin = &pkg.manifest.identity;
            ensure!(
                e.current.manifest.identity.kind == pin.kind,
                "extension kind changed"
            );
            if let Some(i) = e
                .archived
                .iter()
                .position(|p| p.manifest.identity.version == pin.version)
            {
                ensure!(e.archived[i] == pkg, "archived extension package mismatch");
                e.archived.remove(i);
            } else {
                ensure!(
                    !e.versions()
                        .any(|p| p.manifest.identity.version == pin.version),
                    "extension version already active or available for rollback"
                );
            }
            e.rollback.push(std::mem::replace(&mut e.current, pkg));
        } else {
            ensure!(!reg.contains_key(&id), "extension already registered");
            reg.insert(
                id.clone(),
                Entry {
                    enabled: true,
                    current: pkg,
                    archived: vec![],
                    rollback: vec![],
                },
            );
        }
        Ok(reg[&id].summary())
    })
}
pub enum Change {
    Enable,
    Disable,
    Rollback,
}
pub fn configure(data: &Path, id: &str, op: Change) -> Result<Value> {
    change(data, |reg| {
        let e = reg.get_mut(id).context("extension not registered")?;
        match op {
            Change::Enable => e.enabled = true,
            Change::Disable => e.enabled = false,
            Change::Rollback => {
                let prior = e.rollback.pop().context(
                    "no previous extension version. Use update with a verified package to activate an archived version",
                )?;
                e.archived.push(std::mem::replace(&mut e.current, prior));
            }
        }
        Ok(e.summary())
    })
}
pub async fn inspect(data: &Path, id: &str) -> Result<Value> {
    let reg = Snapshot::load(data)?.entries;
    let entry = reg.get(id).context("extension not registered")?;
    ensure!(entry.enabled, "extension disabled");
    host::probe(&entry.current).await?;
    Ok(entry.summary())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_snapshot_survives_atomic_update_but_does_not_authorize_execution() -> Result<()> {
        let data = tempfile::tempdir()?;
        let dir = data.path();
        let fixture: Value =
            serde_json::from_str(include_str!("../../../docs/extensions/v1/report.json"))?;
        let module = include_str!("../../../sdk/examples/report.js");
        let mut current = json!({"manifest":fixture["manifest"],"module":module});
        current["manifest"]["identity"]["sha256"] = json!(digest(module));
        let id = current["manifest"]["identity"]["id"].as_str().unwrap();
        let path = dir.join("extensions.json");
        fs::write(
            &path,
            json!({(id):{"enabled":true,"current":current,"history":[],"rollback":[]}}).to_string(),
        )?;
        let initial = Snapshot::load(dir)?;
        let pin = initial.active(id, "report")?;
        assert!(Snapshot::changed(dir, Some(initial.revision()))?.is_none());
        std::thread::scope(|s| {
            s.spawn(|| {
                change(dir, |reg| {
                    reg.get_mut(id).unwrap().current.manifest.identity.version =
                        "9.9.9".to_string();
                    Ok(Value::Null)
                })
            })
            .join()
            .unwrap()
        })?;
        assert_eq!(initial.active(id, "report")?, pin);
        initial.check(&pin, "parse")?;
        assert!(check(dir, &pin, "parse").is_err());
        let next = Snapshot::changed(dir, Some(initial.revision()))?.unwrap();
        let updated = next.active(id, "report")?;
        assert_eq!(updated.version, "9.9.9");
        configure(dir, id, Change::Disable)?;
        assert!(check(dir, &updated, "parse").is_err());
        fs::write(&path, b"{bad")?;
        assert!(Snapshot::changed(dir, Some(next.revision())).is_err());
        Ok(())
    }

    #[test]
    fn embedded_contract_matches_the_author_fixtures() -> Result<()> {
        for fixture in [
            include_str!("../../../docs/extensions/v1/delivery.json"),
            include_str!("../../../docs/extensions/v1/source.json"),
            include_str!("../../../docs/extensions/v1/step.json"),
            include_str!("../../../docs/extensions/v1/report.json"),
        ] {
            let item: Value = serde_json::from_str(fixture)?;
            let manifest = &item["manifest"];
            validate(manifest)?;
            let pin: Identity = serde_json::from_value(manifest["identity"].clone())?;
            pin.validate()?;
            for frame in item["valid"].as_array().unwrap() {
                validate(frame)?;
                let mut unexpected = frame.clone();
                unexpected["env"] = json!({});
                assert!(validate(&unexpected).is_err());
            }
            let mut execute = item["valid"][2].clone();
            execute["timeout_ms"] = json!(3600001);
            assert!(validate(&execute).is_err());
            execute["timeout_ms"] = json!(1000);
            execute["input"]["path"] = json!("foreign-file");
            assert!(validate(&execute).is_err());
        }
        Ok(())
    }

    #[test]
    fn legacy_and_withdrawn_packages_are_replay_only_until_explicitly_updated() -> Result<()> {
        let data = tempfile::tempdir()?;
        let dir = data.path();
        let fixture: Value =
            serde_json::from_str(include_str!("../../../docs/extensions/v1/delivery.json"))?;
        let module = include_str!("../../../sdk/examples/delivery.js");
        let mut current = json!({"manifest":fixture["manifest"],"module":module});
        current["manifest"]["identity"]["sha256"] = json!(digest(module));
        let mut legacy = current.clone();
        legacy["manifest"]["identity"]["version"] = json!("1.0.1");
        let pin: Identity = serde_json::from_value(legacy["manifest"]["identity"].clone())?;
        let path = dir.join("extensions.json");
        let old = json!({(&pin.id): {"current":current,"history":[legacy],"enabled":true}});
        fs::write(&path, old.to_string())?;
        assert!(configure(dir, &pin.id, Change::Rollback).is_err());
        assert_eq!(fs::read_to_string(&path)?, old.to_string());
        check(dir, &pin, "reconcile")?;
        let mut wrong = pin.clone();
        wrong.sha256 = "0".repeat(64);
        assert!(check(dir, &wrong, "reconcile").is_err());
        configure(dir, &pin.id, Change::Disable)?;
        assert!(available(dir)?.is_empty());
        assert!(check(dir, &pin, "verify").is_err());
        configure(dir, &pin.id, Change::Enable)?;
        assert_eq!(available(dir)?.len(), 2);
        check(dir, &pin, "verify")?;
        Ok(())
    }

    #[test]
    fn concurrent_registration_cannot_replace_the_registry() -> Result<()> {
        let data = tempfile::tempdir()?;
        let path = data.path().join("extensions.json");
        fs::write(&path, "{}")?;
        let lock = File::create(data.path().join("extensions.lock"))?;
        lock.try_lock()?;
        assert!(lock_registry(data.path()).is_err());
        drop(lock);
        let _reader = lock_registry(data.path())?;
        let _second = lock_registry(data.path())?;
        let result = change(data.path(), |_| panic!("writer entered locked registry"));
        assert!(result.is_err());
        assert_eq!(fs::read(path)?, b"{}");
        Ok(())
    }
}
