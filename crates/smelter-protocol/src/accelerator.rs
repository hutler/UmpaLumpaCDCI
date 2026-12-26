//! Negotiated independently of the WebSocket and extension protocols.
use crate::{Job, Plan, Source};
use anyhow::{Result, ensure};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

pub const ACCELERATOR_WIRE: u16 = 1;
pub const ACCELERATOR_TTL_MS: u64 = 60_000;

/// Explicit null must not silently disable the requested policy.
pub(crate) fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    de: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceleratorMode {
    Prefer,
    Required,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceleratorSpec {
    pub provider: String,
    pub profile: String,
    pub mode: AcceleratorMode,
    /// Assigned by the server, never supplied by a project.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub pin: Option<AcceleratorPin>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceleratorPin {
    pub wire: u16,
    pub version: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceleratorProfile {
    pub provider: String,
    pub profile: String,
    pub pin: AcceleratorPin,
    pub projects: Vec<String>,
    pub ready: bool,
    pub measured_at_ms: u64,
}

/// Missing counters mean unknown. Only successful compilation is credited as remote.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Acceleration {
    pub started: bool,
    pub fallback: bool,
    pub duration_ms: u64,
    pub local: Option<u64>,
    pub remote: Option<u64>,
    pub retried: Option<u64>,
    pub cached: Option<u64>,
    pub incomplete: bool,
}

impl AcceleratorPin {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.wire == ACCELERATOR_WIRE, "unsupported accelerator API");
        ensure!(
            (1..=64).contains(&self.version.len())
                && self
                    .version
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_')),
            "invalid accelerator version"
        );
        ensure!(
            self.sha256.len() == 64
                && self
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "invalid accelerator profile digest"
        );
        Ok(())
    }
}

impl AcceleratorSpec {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.provider == "uba", "unknown accelerator provider");
        ensure!(
            (1..=64).contains(&self.profile.len())
                && self
                    .profile
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
            "invalid accelerator profile"
        );
        if let Some(pin) = &self.pin {
            pin.validate()?;
        }
        Ok(())
    }
}

/// Hash every mount. A branch, stream or source type change requires an explicit grant.
pub fn accelerator_project(sources: &[Source]) -> String {
    let mut mounts: Vec<_> = sources
        .iter()
        .map(|s| (&s.kind, &s.url, &s.branch, &s.stream, &s.path))
        .collect();
    mounts.sort_unstable();
    let bytes = serde_json::to_vec(&mounts).expect("strings and options serialize");
    hex::encode(Sha256::digest(bytes))
}

pub fn validate_accelerator_sources(sources: &[Source]) -> Result<()> {
    ensure!(!sources.is_empty(), "accelerator requires project sources");
    ensure!(
        sources
            .iter()
            .all(|s| matches!(s.kind.as_str(), "git" | "lode")
                && s.pr.is_none()
                && s.shelf.is_none()
                && s.patches.is_empty()),
        "accelerator requires trusted, unpatched Git or Lode sources without PRs or shelves"
    );
    Ok(())
}

pub fn validate_accelerator_job(plan: &Plan, job: &Job) -> Result<()> {
    let Some(spec) = &job.accelerator else {
        return Ok(());
    };
    spec.validate()?;
    ensure!(
        spec.pin.is_none(),
        "accelerator pin is assigned by the server"
    );
    ensure!(!plan.isolated, "isolated jobs cannot use accelerators");
    ensure!(
        job.step.is_none(),
        "accelerator requires a command, not a step"
    );
    ensure!(!job.publish, "publishing jobs cannot use accelerators");
    ensure!(!job.safe_retry, "accelerator forbids safe_retry");
    validate_accelerator_sources(&plan.sources)?;
    crate::uba::validate_project(&job.command, &plan.sources)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Assignment, Capabilities};
    use serde_json::{from_value, json, to_value};

    fn project() -> Source {
        Source {
            kind: "git".into(),
            url: "https://example.invalid/probe".into(),
            branch: "main".into(),
            path: "src".into(),
            ..Default::default()
        }
    }

    #[test]
    fn legacy_defaults_and_strict_opt_in() {
        for value in [
            to_value(Job::default()).unwrap(),
            to_value(Assignment::default()).unwrap(),
            to_value(Capabilities::default()).unwrap(),
        ] {
            assert!(!value.to_string().contains("accel"));
        }
        let caps: Capabilities = from_value(json!({"os":"windows"})).unwrap();
        assert!(caps.accelerator_wire.is_none() && caps.accelerators.is_empty());
        for spec in [
            json!(null),
            json!({"provider":"uba","profile":"ok","mode":"disabled"}),
            json!({"provider":"uba","profile":"ok","mode":"prefer","pin":null}),
            json!({"provider":"uba","profile":"ok","mode":"prefer","url":"remote"}),
        ] {
            assert!(from_value::<Job>(json!({"accelerator":spec})).is_err());
        }
    }

    #[test]
    fn project_scopes_include_all_mounts_but_not_revision() {
        let a = project();
        let mut b = a.clone();
        b.path = "other".into();
        let digest = accelerator_project(&[a.clone(), b.clone()]);
        b.revision = "other-commit".into();
        assert_eq!(digest, accelerator_project(&[b.clone(), a.clone()]));
        assert_ne!(digest, accelerator_project(std::slice::from_ref(&a)));
        for field in ["url", "kind", "path", "branch", "stream"] {
            let mut other = to_value(&b).unwrap();
            other[field] = json!("changed");
            assert_ne!(
                digest,
                accelerator_project(&[a.clone(), from_value(other).unwrap()])
            );
        }
    }

    #[test]
    fn both_modes_require_trusted_command() {
        for mode in ["required", "prefer"] {
            let job: Job = from_value(json!({
                "command":["ubt","Probe","Win64","Development","-Project=src/Probe.uproject"],
                "accelerator":{"provider":"uba","profile":"default","mode":mode}
            }))
            .unwrap();
            let mut plan = Plan {
                sources: vec![project()],
                ..Default::default()
            };
            validate_accelerator_job(&plan, &job).unwrap();
            for mut bad in [
                Job {
                    safe_retry: true,
                    ..job.clone()
                },
                Job {
                    publish: true,
                    ..job.clone()
                },
                Job {
                    step: Some(Default::default()),
                    ..job.clone()
                },
            ] {
                assert!(validate_accelerator_job(&plan, &bad).is_err());
                bad.accelerator = None;
                validate_accelerator_job(&plan, &bad).unwrap();
            }
            for key in ["profile", "provider", "pin"] {
                let mut bad = to_value(&job).unwrap();
                bad["accelerator"][key] = if key == "pin" {
                    json!({"wire":1,"version":"1","sha256":"a".repeat(64)})
                } else {
                    json!("../bad")
                };
                assert!(validate_accelerator_job(&plan, &from_value(bad).unwrap()).is_err());
            }
            plan.isolated = true;
            assert!(validate_accelerator_job(&plan, &job).is_err());
            plan.isolated = false;
            for sources in [
                vec![],
                vec![Source {
                    pr: Some(Default::default()),
                    ..project()
                }],
                vec![Source {
                    shelf: Some(Default::default()),
                    ..project()
                }],
                vec![Source {
                    patches: vec!["patch".into()],
                    ..project()
                }],
                vec![Source {
                    kind: "extension".into(),
                    ..project()
                }],
            ] {
                plan.sources = sources;
                assert!(validate_accelerator_job(&plan, &job).is_err());
            }
        }
    }
}
