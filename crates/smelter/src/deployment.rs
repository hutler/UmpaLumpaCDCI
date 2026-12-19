//! Public protocol. Machine paths, executable names and credentials never cross this boundary.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fs, path::Path};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Steam,
    Folder,
}

impl Provider {
    pub fn rollback(self) -> bool {
        matches!(self, Self::Steam)
    }

    pub fn accepts(self, status: &str, remote: &str, assignment: &str) -> bool {
        match self {
            Self::Steam => {
                matches!(status, "uploaded" | "verified" | "restored" | "reconciled")
                    && remote
                        .parse::<u32>()
                        .is_ok_and(|n| n > 0 && remote == n.to_string())
            }
            Self::Folder => status == "verified" && remote == assignment,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub id: String,
    pub project: String,
    pub label: String,
    pub provider: Provider,
    pub destination: String,
    pub fingerprint: String,
    pub rollback: bool,
}

/// Two different depots can both switch the same Steam application branch.
/// Derive this key from the canonical v1 export without changing its wire hash.
#[derive(PartialEq, Eq, Hash)]
pub enum Scope<'a> {
    Steam { app_id: u32, branch: &'a str },
    Folder(&'a str),
}

pub fn steam_destination(app_id: u32, depot_id: u32) -> String {
    format!("App {app_id} / Depot {depot_id} / qa")
}

impl Target {
    pub fn scope(&self) -> Option<Scope<'_>> {
        match self.provider {
            Provider::Folder => Some(Scope::Folder(&self.fingerprint)),
            Provider::Steam => {
                let (app, rest) = self
                    .destination
                    .strip_prefix("App ")?
                    .split_once(" / Depot ")?;
                let (depot, branch) = rest.split_once(" / ")?;
                let app_id = app.parse().ok()?;
                let depot_id = depot.parse().ok()?;
                (app_id > 0
                    && depot_id > 0
                    && self.destination == steam_destination(app_id, depot_id))
                .then_some(Scope::Steam { app_id, branch })
            }
        }
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub version: u8,
    pub targets: Vec<Target>,
}
pub fn fingerprint<T: Serialize>(v: &T) -> Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(v)?)))
}
impl Catalog {
    pub fn load(dir: &Path) -> Result<Self> {
        let file = dir.join("destinations.json");
        if !file.try_exists()? {
            return Ok(Self::default());
        }
        Self::read(&file)
    }

    pub fn read(file: &Path) -> Result<Self> {
        let catalog: Self = serde_json::from_slice(&fs::read(file)?)
            .map_err(|_| anyhow::anyhow!("invalid destinations.json"))?;
        catalog.validate()?;
        Ok(catalog)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1 && !self.targets.is_empty() && self.targets.len() <= 64,
            "expected 1 to 64 destinations in v1 catalog"
        );
        let mut ids = HashSet::new();
        let mut fingerprints = HashSet::new();
        let mut destinations = HashSet::new();
        let mut scopes = HashSet::new();
        for t in &self.targets {
            ensure!(
                crate::config::identifier(&t.id)
                    && t.id.len() <= 64
                    && ids.insert(t.id.to_ascii_lowercase())
                    && crate::config::identifier(&t.project)
                    && !t.label.trim().is_empty()
                    && t.label.len() <= 120
                    && !t.label.chars().any(char::is_control)
                    && t.fingerprint.len() == 64
                    && t.fingerprint.bytes().all(|b| b.is_ascii_hexdigit())
                    && fingerprints.insert(&t.fingerprint)
                    && destinations.insert(&t.destination)
                    && t.rollback == t.provider.rollback()
                    && !t.destination.is_empty()
                    && t.destination.len() <= 128
                    && !t.destination.chars().any(char::is_control),
                "invalid or duplicate deployment target"
            );
            let scope = t.scope().ok_or_else(|| {
                anyhow::anyhow!("invalid Steam destination in v1 catalog; re-export deploy.json")
            })?;
            ensure!(
                scopes.insert(scope),
                "duplicate publication scope: use one target per Steam AppID and branch"
            );
        }
        Ok(())
    }
}
#[derive(Serialize, Deserialize, Clone)]
pub struct State {
    #[serde(default)]
    pub created_at: Option<i64>,
    #[serde(default)]
    pub last_seen: Option<i64>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub phase: Option<String>,
    pub target: Target,
    pub run_id: Option<String>,
    pub attempt_id: Option<String>,
    pub status: String,
    pub assignment: Option<String>,
    pub remote_id: Option<String>,
    pub operation: Option<String>,
}
#[derive(Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(default)]
    pub delivery_version: u8,
    pub revision: String,
    pub assignment: Option<String>,
    pub sha256: Option<String>,
    pub action: Option<String>,
    pub targets: Vec<State>,
}
