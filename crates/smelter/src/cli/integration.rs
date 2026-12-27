//! Offline only. A matching profile is not proof of authorization.
use serde_json::json;
use smelter_protocol::integration_profile::{BuildLink, IntegrationProfile};
use std::{fs::File, io::Read, path::Path, process::ExitCode};

fn input(path: &Path) -> Option<Vec<u8>> {
    const LIMIT: u64 = 1024 * 1024;
    let file = File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= LIMIT as usize).then_some(bytes)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposed {
    schema_version: u32,
    installation_id: String,
    bindings: Vec<Binding>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    local_id: String,
    subject_ref: String,
    project_id: String,
}

fn check_bindings(
    profile: &IntegrationProfile,
    path: &Path,
    data: &Path,
) -> Result<(), &'static str> {
    use std::collections::HashMap;
    let proposed: Proposed = serde_json::from_slice(&input(path).ok_or("bindings_unreadable")?)
        .map_err(|_| "invalid_bindings")?;
    if proposed.schema_version != 1 {
        return Err("unsupported_version");
    }
    let mappings: HashMap<_, _> = profile
        .smelter_projects(&proposed.installation_id)
        .map_err(|e| e.code())?
        .collect();
    let names = crate::server::projects::registry_names(
        &input(&data.join("projects.json")).ok_or("registry_unreadable")?,
    )
    .ok_or("invalid_registry")?;
    if mappings.values().any(|name| !names.contains(*name)) {
        return Err("unregistered_project");
    }
    if proposed.bindings.is_empty() {
        return Err("invalid_bindings");
    }
    // Compare opaque operator-chosen references only. Never echo identities.
    let mut locals = HashMap::new();
    let mut subjects = HashMap::new();
    for b in &proposed.bindings {
        let valid = |v: &str| {
            !v.is_empty() && v.trim() == v && v.len() <= 256 && !v.chars().any(char::is_control)
        };
        if !valid(&b.local_id) || !valid(&b.subject_ref) {
            return Err("invalid_bindings");
        }
        if !mappings.contains_key(b.project_id.as_str()) {
            return Err("unmapped");
        }
        let value = (&b.subject_ref, &b.project_id);
        if locals
            .insert(&b.local_id, value)
            .is_some_and(|old| old != value)
            || subjects
                .insert(&b.subject_ref, &b.local_id)
                .is_some_and(|old| old != &b.local_id)
        {
            return Err("binding_conflict");
        }
    }
    Ok(())
}

fn validate(
    profile: &Path,
    link: Option<&Path>,
    bindings: Option<&Path>,
    data: &Path,
) -> Result<usize, &'static str> {
    let profile = IntegrationProfile::parse(&input(profile).ok_or("profile_unreadable")?)
        .map_err(|e| e.code())?;
    if let Some(path) = link {
        let link =
            BuildLink::parse(&input(path).ok_or("link_unreadable")?).map_err(|e| e.code())?;
        profile.resolve(&link).map_err(|e| e.code())?;
    }
    if let Some(path) = bindings {
        check_bindings(&profile, path, data)?;
    }
    Ok(profile.installations())
}

pub(super) fn check(
    profile: &Path,
    link: Option<&Path>,
    bindings: Option<&Path>,
    data: &Path,
) -> ExitCode {
    let result = validate(profile, link, bindings, data);
    let mut report = json!({
        "version":env!("CARGO_PKG_VERSION"),"protocol":1,"ok":result.is_ok(),
        "link_supplied":link.is_some(),"bindings_supplied":bindings.is_some(),"authorization":"not_checked","online":false,
        "capabilities":["profile_validation","binding_plan","build_reference","psina_stdio"]
    });
    let status = match result {
        Ok(count) => {
            report["installations"] = json!(count);
            ExitCode::SUCCESS
        }
        Err(code) => {
            report["error"] = json!(code);
            report["hint"] = json!(match code {
                "unsupported_project_name" =>
                    "F14 requires 1-96 ASCII letters, digits, '-' or '_', starting with a letter or digit.",
                "binding_conflict" =>
                    "Use one local ID and one subject per binding. Neither can span projects.",
                "unregistered_project" =>
                    "Match every mapped local project to projects.json, including case.",
                "registry_unreadable" | "invalid_registry" =>
                    "Check --data-dir and run check-projects.",
                "unmapped" => "Check installation_id and project_id against the profile.",
                "bindings_unreadable" | "invalid_bindings" =>
                    "Supply a nonempty binding plan using docs/integrations/bindings.json.",
                _ =>
                    "Check the input files and schema version against docs/integrations/README.md.",
            });
            ExitCode::FAILURE
        }
    };
    println!("{report}");
    status
}
