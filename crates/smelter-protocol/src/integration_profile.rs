//! Smelter's local, non-authorizing projection of PSina v1 registrations.
//! Parsing never connects to a supplied origin and never includes input in errors.
use serde::{Deserialize, Deserializer};
use std::collections::HashSet;
use url::Url;
use uuid::Uuid;

const MAX_INTEGER: u64 = (1 << 53) - 1; // Shared with JavaScript consumers.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileError {
    InvalidProfile,
    UnsupportedProjectName,
    InvalidLink,
    UnsupportedVersion,
    Unmapped,
    UnsupportedOperation,
}

use ProfileError::*;

impl ProfileError {
    pub fn code(self) -> &'static str {
        match self {
            InvalidProfile => "invalid_profile",
            UnsupportedProjectName => "unsupported_project_name",
            InvalidLink => "invalid_link",
            UnsupportedVersion => "unsupported_version",
            Unmapped => "unmapped",
            UnsupportedOperation => "unsupported_operation",
        }
    }
}

impl std::fmt::Display for ProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}
impl std::error::Error for ProfileError {}

// An absent optional pin is different from an explicitly malformed or null pin.
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn id(value: &str) -> bool {
    value.len() <= 96
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// F14 project identifiers are narrower than standalone registry names.
pub fn project_name(value: &str) -> bool {
    id(value)
}

fn alias(value: &str) -> bool {
    value.len() <= 128
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn host(origin: &str) -> Option<String> {
    let url = Url::parse(origin).ok()?;
    if origin.len() > 260
        || url.scheme() != "https"
        || url.port() == Some(0)
        || url.origin().ascii_serialization() != origin
    {
        return None;
    }
    let h = url.host_str()?;
    (!h.ends_with('.') && !h.contains('*')).then(|| h.to_owned())
}

#[derive(Clone, Copy, Deserialize, Eq, Hash, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Product {
    Smelter,
    Lode,
    Shnir,
}

impl Product {
    fn supports(self, operation: &str) -> bool {
        match self {
            Self::Smelter => matches!(
                operation,
                "runs.read"
                    | "logs.read"
                    | "channel.package"
                    | "build.start"
                    | "build.cancel"
                    | "build.retry"
                    | "build.publish"
            ),
            Self::Lode => matches!(
                operation,
                "revision.read" | "path.read" | "path.write" | "shelf.propose"
            ),
            Self::Shnir => matches!(operation, "summary.read" | "operator" | "raw.read"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mapping {
    project_id: String,
    local_project: String,
    #[serde(default, deserialize_with = "present")]
    depot: Option<String>,
    #[serde(default, deserialize_with = "present")]
    depot_id: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Installation {
    product: Product,
    instance: String,
    installation_id: String,
    origin: String,
    client_id: String,
    product_version: String,
    adapter_version: String,
    contract_version: u32,
    capability_version: u32,
    capabilities: Vec<String>,
    projects: Vec<Mapping>,
}

impl Installation {
    fn require(&self, op: &str) -> Result<(), ProfileError> {
        self.capabilities
            .iter()
            .any(|c| c == op)
            .then_some(())
            .ok_or(UnsupportedOperation)
    }

    fn validate(&self) -> Result<(), ProfileError> {
        if self.contract_version != 1 || self.capability_version != 1 {
            return Err(UnsupportedVersion);
        }
        let mut operations = HashSet::new();
        if !id(&self.installation_id)
            || !alias(&self.instance)
            || !alias(&self.product_version)
            || self.adapter_version.len() > 96
            || !alias(&self.adapter_version.replace('+', "-"))
            || !(1..=128).contains(&self.client_id.len())
            || !self
                .client_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
            || self
                .capabilities
                .iter()
                .any(|c| !self.product.supports(c) || !operations.insert(c))
            || self.projects.is_empty()
        {
            return Err(InvalidProfile);
        }
        let mut projects = HashSet::new();
        let mut locals = HashSet::new();
        for m in &self.projects {
            if self.product == Product::Smelter && !project_name(&m.local_project) {
                return Err(UnsupportedProjectName);
            }
            let depot_ok = match (&m.depot, m.depot_id) {
                (Some(name), Some(n)) => {
                    self.product == Product::Lode && alias(name) && positive(n)
                }
                (None, None) => self.product != Product::Lode,
                _ => false,
            };
            if !id(&m.project_id)
                || !id(&m.local_project)
                || !depot_ok
                || !projects.insert(&m.project_id)
                || !locals.insert(&m.local_project)
            {
                return Err(InvalidProfile);
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    schema_version: u32,
    issuer: String,
    installations: Vec<Installation>,
}

pub struct IntegrationProfile(Vec<Installation>);

impl IntegrationProfile {
    pub fn parse(bytes: &[u8]) -> Result<Self, ProfileError> {
        let p: Profile = serde_json::from_slice(bytes).map_err(|_| InvalidProfile)?;
        if p.schema_version != 1 {
            return Err(UnsupportedVersion);
        }
        let mut ids = HashSet::new();
        let mut aliases = HashSet::new();
        let mut clients = HashSet::new();
        let mut hosts = HashSet::from([host(&p.issuer).ok_or(InvalidProfile)?]);
        if !p
            .installations
            .iter()
            .any(|i| i.product == Product::Smelter)
        {
            return Err(InvalidProfile);
        }
        for i in &p.installations {
            i.validate()?;
            if !ids.insert(&i.installation_id)
                || !aliases.insert((i.product, &i.instance))
                || !clients.insert(&i.client_id)
                || !hosts.insert(host(&i.origin).ok_or(InvalidProfile)?)
            {
                return Err(InvalidProfile);
            }
        }
        Ok(Self(p.installations))
    }

    pub fn installations(&self) -> usize {
        self.0.len()
    }

    /// Local names of one exact Smelter installation. No lookup by alias.
    pub fn smelter_projects(
        &self,
        installation: &str,
    ) -> Result<impl Iterator<Item = (&str, &str)>, ProfileError> {
        let site = self
            .0
            .iter()
            .find(|i| i.product == Product::Smelter && i.installation_id == installation)
            .ok_or(Unmapped)?;
        Ok(site
            .projects
            .iter()
            .map(|m| (m.project_id.as_str(), m.local_project.as_str())))
    }

    fn mapping(
        &self,
        product: Product,
        installation: &str,
        project: &str,
    ) -> Result<(&Installation, &Mapping), ProfileError> {
        let site = self
            .0
            .iter()
            .find(|i| i.product == product && i.installation_id == installation)
            .ok_or(Unmapped)?;
        let mapping = site
            .projects
            .iter()
            .find(|m| m.project_id == project)
            .ok_or(Unmapped)?;
        Ok((site, mapping))
    }

    /// Offline consistency only. The reader's current session and the authoritative
    /// local installation must be checked independently on every operation.
    pub fn resolve(&self, link: &BuildLink) -> Result<&str, ProfileError> {
        let link = &link.0;
        let (site, m) = self.mapping(Product::Smelter, &link.installation_id, &link.project_id)?;
        if m.local_project != link.local_project {
            return Err(Unmapped);
        }
        site.require("runs.read")?;
        if link.channel.is_some() {
            site.require("channel.package")?;
        }
        if let Some(src) = &link.lode {
            let (source, binding) =
                self.mapping(Product::Lode, &src.installation_id, &link.project_id)?;
            if binding.depot.as_ref() != Some(&src.depot) || binding.depot_id != Some(src.depot_id)
            {
                return Err(Unmapped);
            }
            source.require("revision.read")?;
            source.require("path.read")?;
        }
        Ok(&m.local_project)
    }
}

fn positive(n: u64) -> bool {
    (1..=MAX_INTEGER).contains(&n)
}

fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn uuid(s: &str) -> bool {
    Uuid::parse_str(s).is_ok_and(|id| !id.is_nil() && id.to_string() == s)
}

fn relative(s: &str) -> bool {
    !s.contains(['\\', ':', '*', '?', '"', '<', '>', '|', '#', '%'])
        && !s.chars().any(char::is_control)
        && s.split('/')
            .all(|c| !c.is_empty() && !c.ends_with(['.', ' ']))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifact {
    path: String,
    size: u64,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Channel {
    name: String,
    assignment_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LodePin {
    installation_id: String,
    depot: String,
    depot_id: u64,
    branch: String,
    revision: u64,
    #[serde(default, deserialize_with = "present")]
    shelf: Option<crate::Shelf>,
    path: String,
    #[serde(default, deserialize_with = "present")]
    object_id: Option<String>,
}

impl LodePin {
    fn valid(&self) -> bool {
        id(&self.installation_id)
            && alias(&self.depot)
            && positive(self.depot_id)
            && positive(self.revision)
            && relative(&self.path)
            && self.branch.len() <= 128
            && !self.branch.starts_with('-')
            && relative(&self.branch)
            && self
                .shelf
                .as_ref()
                .is_none_or(|s| positive(s.id) && positive(s.version))
            && self.object_id.as_deref().is_none_or(digest)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    schema_version: u32,
    installation_id: String,
    project_id: String,
    local_project: String,
    pipeline_id: String,
    run_id: String,
    attempt_id: String,
    #[serde(default, deserialize_with = "present")]
    artifact: Option<Artifact>,
    #[serde(default, deserialize_with = "present")]
    channel: Option<Channel>,
    #[serde(default, deserialize_with = "present")]
    lode: Option<LodePin>,
}

pub struct BuildLink(Link);

impl BuildLink {
    pub fn parse(bytes: &[u8]) -> Result<Self, ProfileError> {
        let l: Link = serde_json::from_slice(bytes).map_err(|_| InvalidLink)?;
        if l.schema_version != 1 {
            return Err(UnsupportedVersion);
        }
        if !id(&l.installation_id)
            || !id(&l.project_id)
            || !id(&l.local_project)
            || !uuid(&l.pipeline_id)
            || !uuid(&l.run_id)
            || !uuid(&l.attempt_id)
            || l.artifact
                .as_ref()
                .is_some_and(|a| !relative(&a.path) || a.size > MAX_INTEGER || !digest(&a.sha256))
            || l.channel.as_ref().is_some_and(|c| {
                l.artifact.is_none()
                    || !matches!(c.name.as_str(), "qa" | "release-candidate")
                    || !uuid(&c.assignment_id)
            })
            || l.lode.as_ref().is_some_and(|s| !s.valid())
        {
            return Err(InvalidLink);
        }
        Ok(Self(l))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const PROFILE: &[u8] = include_bytes!("../../../docs/integrations/psina-profile.json");
    const CARD: &[u8] = include_bytes!("../../../docs/integrations/build-card.json");
    const CHANNEL: &[u8] = include_bytes!("../../../docs/integrations/channel-package.json");
    const SOURCE: &[u8] = include_bytes!("../../../docs/integrations/source-shelf.json");

    fn changed(bytes: &[u8], pointer: &str, value: Value) -> Vec<u8> {
        let mut v: Value = serde_json::from_slice(bytes).unwrap();
        *v.pointer_mut(pointer).unwrap() = value;
        serde_json::to_vec(&v).unwrap()
    }

    fn check(profile: &[u8], link: &[u8]) -> Result<String, ProfileError> {
        Ok(IntegrationProfile::parse(profile)?
            .resolve(&BuildLink::parse(link)?)?
            .into())
    }

    #[test]
    fn exact_installation_and_project_are_required() {
        for bytes in [CARD, CHANNEL, SOURCE] {
            assert_eq!(check(PROFILE, bytes).unwrap(), "Tide");
        }
        let other = changed(CHANNEL, "/installation_id", json!("ci-b"));
        assert_eq!(check(PROFILE, &other), Err(UnsupportedOperation));
        for (field, val) in [
            ("/project_id", "Tide"),
            ("/local_project", "tide"),
            ("/installation_id", "source-a"),
        ] {
            assert_eq!(
                check(PROFILE, &changed(CARD, field, json!(val))),
                Err(Unmapped)
            );
        }
        assert_eq!(
            check(
                PROFILE,
                include_bytes!("../../../docs/integrations/unmapped-card.json")
            ),
            Err(Unmapped)
        );
        assert_eq!(
            check(
                PROFILE,
                include_bytes!("../../../docs/integrations/invalid-head.json")
            ),
            Err(InvalidLink)
        );
        let replaced = changed(SOURCE, "/lode/depot_id", json!(18));
        assert_eq!(check(PROFILE, &replaced), Err(Unmapped));
    }

    #[test]
    fn no_implicit_aliases_origins_or_secrets() {
        for address in [
            "http://ci.test",
            "https://ci.test/",
            "https://secret@ci.test",
            "https://ci.test?token=x",
            "https://ci.test#secret",
            "https://ci.test:0",
            "https://ci.test:443",
            "https://ci.test/a/..",
            "https://ci.test\\x",
            "https://ci.test:7443/path",
            "https://accounts.example.org:7443",
        ] {
            let bytes = changed(PROFILE, "/installations/0/origin", json!(address));
            assert_eq!(check(&bytes, CARD), Err(InvalidProfile));
        }
        for (key, value) in [
            ("instance", "lab"),
            ("installation_id", "ci-a"),
            ("client_id", "sample-lab"),
            ("origin", "https://ci-a.example.org"),
            ("client_id", "user@example.org"),
        ] {
            let bytes = changed(PROFILE, &format!("/installations/1/{key}"), json!(value));
            assert_eq!(check(&bytes, CARD), Err(InvalidProfile));
        }
        let invalid =
            String::from_utf8_lossy(PROFILE).replacen('{', r#"{"client_secret":"sentinel","#, 1);
        assert_eq!(
            check(invalid.as_bytes(), CARD).unwrap_err().to_string(),
            "invalid_profile"
        );
        let duplicated = String::from_utf8_lossy(CARD).replacen('{', r#"{"run_id":"ignored","#, 1);
        assert_eq!(check(PROFILE, duplicated.as_bytes()), Err(InvalidLink));
        for p in [
            "/schema_version",
            "/installations/0/contract_version",
            "/installations/1/capability_version",
        ] {
            assert_eq!(
                check(&changed(PROFILE, p, json!(2)), CARD),
                Err(UnsupportedVersion)
            );
        }
    }

    #[test]
    fn reject_weakened_or_ambiguous_pins() {
        for (path, val) in [
            ("/artifact/path", json!("../escape")),
            ("/artifact/path", json!("a%2fb")),
            ("/artifact/path", json!("C:/x")),
            ("/artifact/path", json!("/root")),
            ("/artifact/size", json!(MAX_INTEGER + 1)),
            ("/artifact/sha256", json!("A".repeat(64))),
            ("/attempt_id", json!(null)),
            ("/channel/name", json!("default")),
            ("/channel/assignment_id", json!("latest")),
            ("/channel", json!(null)),
        ] {
            assert_eq!(
                check(PROFILE, &changed(CHANNEL, path, val)),
                Err(InvalidLink)
            );
        }
        for (path, val) in [
            ("/lode/shelf/version", json!(0)),
            ("/lode/revision", json!(0)),
            ("/lode/shelf", json!(null)),
            ("/lode/path", json!("../src")),
            ("/lode/object_id", json!("HEAD")),
        ] {
            assert_eq!(
                check(PROFILE, &changed(SOURCE, path, val)),
                Err(InvalidLink)
            );
        }
    }
}
