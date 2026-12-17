use super::{Run, Status};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// An immutable, fully expanded snapshot. A retry copies it instead of reading YAML.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub version: u32,
    pub config_hash: String,
    #[serde(default)]
    pub sources: Vec<Source>,
    #[serde(default)]
    pub parameters: BTreeMap<String, String>,
    pub jobs: BTreeMap<String, Job>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub kind: String,
    pub url: String,
    #[serde(default = "main_branch")]
    pub branch: String,
    pub path: String,
    #[serde(default)]
    pub revision: String,
}

fn main_branch() -> String {
    "main".into()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Requirements {
    pub labels: Vec<String>,
    pub os: Option<String>,
    pub tools: BTreeMap<String, String>,
    pub memory_mb: u64,
    pub disk_mb: u64,
    pub gpu: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub from: String,
    pub path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub command: Vec<String>,
    #[serde(default)]
    pub needs: Vec<String>,
    #[serde(default)]
    pub artifacts: Vec<String>,
    #[serde(default)]
    pub inputs: Vec<Input>,
    #[serde(default)]
    pub requires: Requirements,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub safe_retry: bool,
    #[serde(default)]
    pub publish: bool,
}

fn default_timeout() -> u64 {
    3600
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Capabilities {
    pub os: String,
    pub labels: Vec<String>,
    pub tools: BTreeMap<String, String>,
    pub memory_mb: u64,
    pub disk_mb: u64,
    pub gpu: bool,
    /// URLs with warm local checkouts.
    pub cache: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Assignment {
    pub sources: Vec<Source>,
    pub timeout_secs: u64,
    pub artifacts: Vec<String>,
    pub inputs: Vec<ArtifactInput>,
    pub pipeline_id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ArtifactInput {
    pub run_id: String,
    pub path: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Pipeline {
    pub pipeline_id: String,
    pub created_at: i64,
    pub plan: Plan,
    pub status: Status,
    pub runs: Vec<Run>,
}
