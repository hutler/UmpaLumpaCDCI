//! Trusted local bindings. Neither the file nor its paths cross the guest boundary.
use crate::{
    extensions::{self, Identity},
    local,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

const POLICY_LIMIT: u64 = 256 * 1024;
#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Server,
    Agent,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    version: u8,
    sources: Vec<Binding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    role: Role,
    project: String,
    alias: String,
    identity: Identity,
    store: String,
    directory: PathBuf,
    enabled: bool,
}

pub struct SourceGrant {
    data: PathBuf,
    binding: Binding,
    fingerprint: String,
    root: PathBuf,
}
impl SourceGrant {
    pub fn open(
        data: &Path,
        role: Role,
        project: &str,
        alias: &str,
        pin: &Identity,
    ) -> Result<Self> {
        Self::authorize(data, role, project, alias, pin)
            .map_err(|_| anyhow::anyhow!("source permission denied or unavailable"))
    }
    fn authorize(
        data: &Path,
        role: Role,
        project: &str,
        alias: &str,
        pin: &Identity,
    ) -> Result<Self> {
        ensure!(
            !project.is_empty()
                && project.len() <= 128
                && project
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                && local::name(alias)
                && pin.kind == "source",
            "invalid resource"
        );
        let path = data.join("extension-resources.json");
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= POLICY_LIMIT,
            "invalid resource file"
        );
        let mut bytes = Vec::new();
        File::open(path)?
            .take(POLICY_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= POLICY_LIMIT,
            "oversized resource file"
        );
        let policy: Policy = serde_json::from_slice(&bytes)?;
        ensure!(
            policy.version == 1 && policy.sources.len() <= 256,
            "unsupported policy"
        );
        let mut rules = policy.sources.into_iter().filter(|b| {
            b.role == role && b.project == project && b.alias == alias && &b.identity == pin
        });
        let b = rules.next().context("missing binding")?;
        ensure!(
            rules.next().is_none() && b.enabled && local::token(&b.store),
            "ambiguous or disabled binding"
        );
        let root = &b.directory;
        ensure!(
            root.is_absolute() && fs::symlink_metadata(root)?.is_dir(),
            "invalid root"
        );
        let root = root.canonicalize()?;
        let data = data.canonicalize()?;
        ensure!(
            !root.starts_with(&data) && !data.starts_with(&root),
            "overlapping roots"
        );
        // Server and agent may mount the same immutable object store at different paths.
        let fingerprint = hex::encode(Sha256::digest(serde_json::to_vec(&(
            "snapshot-v1",
            project,
            alias,
            pin,
            &b.store,
        ))?));
        extensions::check(
            &data,
            pin,
            match role {
                Role::Server => "resolve",
                Role::Agent => "sync",
            },
        )?;
        Ok(Self {
            data,
            root,
            fingerprint,
            binding: b,
        })
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
    pub fn check(&self) -> Result<()> {
        let b = &self.binding;
        let fresh = Self::open(&self.data, b.role, &b.project, &b.alias, &b.identity)?;
        ensure!(
            fresh.fingerprint == self.fingerprint && fresh.root == self.root,
            "source grant changed"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn exact_local_binding_and_revocation() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let data = temp.path().join("data");
        let root = temp.path().join("depot");
        fs::create_dir(&data)?;
        fs::create_dir(&root)?;
        let module = "const extension={};";
        let pin = Identity {
            id: "tests.source".into(),
            kind: "source".into(),
            sha256: hex::encode(Sha256::digest(module)),
            version: "1.0.0".into(),
        };
        let mut manifest = serde_json::from_str::<serde_json::Value>(include_str!(
            "../../../docs/extensions/v1/source.json"
        ))?["manifest"]
            .clone();
        manifest["identity"] = json!(pin);
        let registry = data.join("extensions.json");
        let mut entries = json!({"tests.source":{"enabled":true,"history":[],"current":{"manifest":manifest,"module":module}}});
        fs::write(&registry, entries.to_string())?;
        let file = data.join("extension-resources.json");
        let mut policy = json!({"version":1,"sources":[{"role":"server","project":"test","alias":"game","identity":pin,"directory":root,"store":"first","enabled":true}]});
        fs::write(&file, policy.to_string())?;
        let open =
            |role, project: &str, alias: &str| SourceGrant::open(&data, role, project, alias, &pin);
        let grant = open(Role::Server, "test", "game")?;
        assert_eq!(grant.root(), root.canonicalize()?);
        assert!(open(Role::Agent, "test", "game").is_err());
        assert!(open(Role::Server, "other", "game").is_err());
        assert!(open(Role::Server, "test", "foreign").is_err());
        assert!(open(Role::Server, "test", "../game").is_err());
        for (key, value) in [
            ("store", json!("second")),
            ("enabled", json!(false)),
            ("directory", json!(data)),
            ("extra", json!(true)),
        ] {
            let mut changed = policy.clone();
            changed["sources"][0][key] = value;
            fs::write(&file, changed.to_string())?;
            assert!(grant.check().is_err());
        }
        policy["sources"][0]["role"] = json!("agent");
        fs::write(&file, policy.to_string())?;
        let agent = open(Role::Agent, "test", "game")?;
        assert_eq!(grant.fingerprint(), agent.fingerprint());
        entries["tests.source"]["enabled"] = json!(false);
        fs::write(&registry, entries.to_string())?;
        assert!(agent.check().is_err());
        fs::write(&file, vec![b' '; POLICY_LIMIT as usize + 1])?;
        assert!(open(Role::Agent, "test", "game").is_err());
        Ok(())
    }
}
