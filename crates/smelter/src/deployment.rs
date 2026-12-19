//! Public protocol. Machine paths, executable names and credentials never cross this boundary.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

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
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1 && !self.targets.is_empty() && self.targets.len() <= 64,
            "expected 1 to 64 destinations in v1 catalog"
        );
        let mut ids = HashSet::new();
        let mut fingerprints = HashSet::new();
        let mut destinations = HashSet::new();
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
        }
        Ok(())
    }
}
#[derive(Serialize, Deserialize, Clone)]
pub struct State {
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
    pub revision: String,
    pub assignment: Option<String>,
    pub sha256: Option<String>,
    pub action: Option<String>,
    pub targets: Vec<State>,
}
