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
    sync::LazyLock,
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
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    manifest_version: u16,
    identity: Identity,
    wire: Vec<u16>,
    actions: Vec<String>,
    permissions: Vec<String>,
}
#[derive(Clone, Deserialize, Serialize)]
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
    history: Vec<Package>,
}
impl Entry {
    fn versions(&self) -> impl Iterator<Item = &Package> {
        std::iter::once(&self.current).chain(&self.history)
    }
    fn summary(&self) -> Value {
        json!({"enabled":self.enabled,"identity":self.current.manifest.identity,
 "actions":self.current.manifest.actions,"permissions":self.current.manifest.permissions,
 "previous": self.history.iter().rev().map(|p|&p.manifest.identity).collect::<Vec<_>>()})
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
fn load(data: &Path) -> Result<Registry> {
    let path = data.join("extensions.json");
    if !path.try_exists()? {
        return Ok(Registry::new());
    }
    let reg: Registry = serde_json::from_slice(&read(&path, REGISTRY_LIMIT)?)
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
    Ok(reg)
}
pub fn list(data: &Path) -> Result<Vec<Value>> {
    Ok(load(data)?.values().map(Entry::summary).collect())
}
pub fn available(data: &Path) -> Result<Vec<Identity>> {
    Ok(load(data)?
        .values()
        .filter(|e| e.enabled)
        .flat_map(Entry::versions)
        .map(|p| p.manifest.identity.clone())
        .collect())
}
pub fn active(data: &Path, id: &str, kind: &str) -> Result<Identity> {
    let reg = load(data)?;
    let entry = reg.get(id).context("extension not registered")?;
    ensure!(
        entry.enabled && entry.current.manifest.identity.kind == kind,
        "extension disabled or wrong kind"
    );
    Ok(entry.current.manifest.identity.clone())
}
fn package(data: &Path, pin: &Identity, action: &str) -> Result<Package> {
    pin.validate()?;
    let reg = load(data)?;
    let p = reg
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
    Ok(p.clone())
}
pub fn check(data: &Path, pin: &Identity, action: &str) -> Result<()> {
    package(data, pin, action).map(drop)
}
fn change(data: &Path, update: impl FnOnce(&mut Registry) -> Result<Value>) -> Result<Value> {
    fs::create_dir_all(data)?;
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(data.join("extensions.lock"))?;
    lock.try_lock().context("extension registry busy")?;
    let mut reg = load(data)?;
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
            ensure!(
                e.current.manifest.identity.kind == pkg.manifest.identity.kind
                    && !e
                        .versions()
                        .any(|p| p.manifest.identity.version == pkg.manifest.identity.version),
                "extension kind changed or version already installed"
            );
            e.history.push(std::mem::replace(&mut e.current, pkg));
        } else {
            ensure!(!reg.contains_key(&id), "extension already registered");
            reg.insert(
                id.clone(),
                Entry {
                    enabled: true,
                    current: pkg,
                    history: vec![],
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
                let prior = e.history.pop().context("no previous extension version")?;
                e.history
                    .insert(0, std::mem::replace(&mut e.current, prior));
            }
        }
        Ok(e.summary())
    })
}
pub async fn inspect(data: &Path, id: &str) -> Result<Value> {
    let reg = load(data)?;
    let entry = reg.get(id).context("extension not registered")?;
    ensure!(entry.enabled, "extension disabled");
    host::probe(&entry.current).await?;
    Ok(entry.summary())
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn concurrent_registration_cannot_replace_the_registry() -> Result<()> {
        let data = tempfile::tempdir()?;
        let path = data.path().join("extensions.json");
        fs::write(&path, "{}")?;
        let lock = File::create(data.path().join("extensions.lock"))?;
        lock.try_lock()?;
        let result = change(data.path(), |_| panic!("writer entered locked registry"));
        assert!(result.is_err());
        assert_eq!(fs::read(path)?, b"{}");
        Ok(())
    }
}
