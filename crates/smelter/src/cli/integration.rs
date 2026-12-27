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

fn validate(profile: &Path, link: Option<&Path>) -> Result<usize, &'static str> {
    let profile = IntegrationProfile::parse(&input(profile).ok_or("profile_unreadable")?)
        .map_err(|e| e.code())?;
    if let Some(path) = link {
        let link =
            BuildLink::parse(&input(path).ok_or("link_unreadable")?).map_err(|e| e.code())?;
        profile.resolve(&link).map_err(|e| e.code())?;
    }
    Ok(profile.installations())
}

pub(super) fn check(profile: &Path, link: Option<&Path>) -> ExitCode {
    let result = validate(profile, link);
    let mut report = json!({
        "version":env!("CARGO_PKG_VERSION"),"protocol":1,"ok":result.is_ok(),
        "link_supplied":link.is_some(),"authorization":"not_checked","online":false,
        "capabilities":["profile_validation","build_reference","psina_stdio"]
    });
    let status = match result {
        Ok(count) => {
            report["installations"] = json!(count);
            ExitCode::SUCCESS
        }
        Err(code) => {
            report["error"] = json!(code);
            ExitCode::FAILURE
        }
    };
    println!("{report}");
    status
}
