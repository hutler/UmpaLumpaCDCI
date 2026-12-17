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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub isolated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<Engine>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Engine {
    pub pipeline: String,
    pub job: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub run_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sha256: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shelf {
    pub id: u64,
    pub version: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullRequest {
    pub number: u64,
    pub base: String,
    pub head: String,
    pub tree: String,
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lfs: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub submodules: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sparse: Vec<String>,
    /// Ordered, inline unified diffs, fixed at plan creation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patches: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<PullRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shelf: Option<Shelf>,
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
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub m2: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub isolation: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Assignment {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub isolated: bool,
    pub sources: Vec<Source>,
    pub timeout_secs: u64,
    pub artifacts: Vec<String>,
    pub inputs: Vec<ArtifactInput>,
    pub pipeline_id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ArtifactInput {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sha256: String,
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
