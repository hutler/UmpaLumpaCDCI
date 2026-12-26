use super::{AcceleratorProfile, AcceleratorSpec, Run, Status, extensions::Identity};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub mod local;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_wire: Option<u16>,
}

pub const EXTENSION_WIRE: u16 = 1;

impl Plan {
    pub fn has_extensions(&self) -> bool {
        self.sources.iter().any(|s| s.extension.is_some())
            || self
                .jobs
                .values()
                .any(|j| j.step.is_some() || j.report.is_some())
    }

    /// Requirements are per job. A plain producer can still use an older agent.
    pub fn agent_extensions<'a>(&'a self, job: &'a Job) -> impl Iterator<Item = &'a Identity> {
        self.sources
            .iter()
            .filter_map(|s| s.pin.as_ref())
            .chain(job.step.iter().filter_map(|s| s.pin.as_ref()))
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<Identity>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tree_sha256: String,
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
pub struct StepSpec {
    pub extension: String,
    pub recipe: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<Identity>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportSpec {
    pub extension: String,
    pub artifact: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<Identity>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    #[serde(
        default,
        deserialize_with = "super::accelerator::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub accelerator: Option<AcceleratorSpec>,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<StepSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<ReportSpec>,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionStatus {
    Ready,
    Invalid,
    TooLarge,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionRegistry {
    pub revision: String,
    pub status: ExtensionStatus,
    pub source_provider: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Capabilities {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accelerator_wire: Option<u16>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub accelerators: Vec<AcceleratorProfile>,
    pub os: String,
    pub labels: Vec<String>,
    pub tools: BTreeMap<String, String>,
    pub memory_mb: u64,
    pub disk_mb: u64,
    /// UTC sample time. Older agents report only disk_mb, with 0 also meaning unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_measured_at_ms: Option<u64>,
    pub gpu: bool,
    /// URLs with warm local checkouts.
    pub cache: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub m2: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub isolation: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extension_wire: Option<u16>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<Identity>,
    /// Presence negotiates a fresh registry check before extension assignment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extension_registry: Option<ExtensionRegistry>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Assignment {
    #[serde(
        default,
        deserialize_with = "super::accelerator::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub accelerator: Option<AcceleratorSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<StepSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_wire: Option<u16>,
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
    pub attempt_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sha256: String,
    pub run_id: String,
    pub path: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Pipeline {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub pipeline_id: String,
    pub created_at: i64,
    pub plan: Plan,
    pub status: Status,
    pub runs: Vec<Run>,
}
