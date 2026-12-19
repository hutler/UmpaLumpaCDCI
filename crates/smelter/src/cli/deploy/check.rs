//! Offline publisher diagnostics. Keep provider messages and paths out of output.
use super::{Adapter, Catalog, Settings, SettingsKind, route};
use anyhow::{Result, ensure};
use serde::Serialize;
use std::{fs, path::Path};

#[derive(Serialize)]
struct Check {
    target: Option<String>,
    code: &'static str,
    ok: bool,
}

impl Check {
    fn error(target: Option<String>, code: &'static str) -> Self {
        Self {
            target,
            code,
            ok: false,
        }
    }
}

fn probe_folder(path: &Path) -> Result<()> {
    let staging = tempfile::Builder::new()
        .prefix(".smelter-check-")
        .tempdir_in(path)?;
    let source = staging.path().join("probe");
    let link = staging.path().join("link");
    fs::write(&source, b"check")?;
    fs::hard_link(&source, &link)?;
    ensure!(fs::read(&link)? == b"check", "probe failed");
    staging.close()?;
    Ok(())
}

fn inspect(dir: &Path, probe: bool, file: Option<&Path>) -> Vec<Check> {
    let mut checks = Vec::new();
    let catalog = match file.map(Catalog::read).transpose() {
        Ok(catalog) => catalog,
        Err(_) => {
            checks.push(Check::error(None, "invalid_destinations"));
            None
        }
    };
    let local = fs::read(dir.join("deploy.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Settings>(&bytes).ok());
    let Some(settings) = local.filter(|s| s.version == 1 && (1..=64).contains(&s.targets.len()))
    else {
        checks.push(Check::error(None, "invalid_deploy_config"));
        return checks;
    };
    let ids: Vec<_> = settings.targets.iter().map(|t| t.id.clone()).collect();
    let mut routes = Vec::new();
    for spec in settings.targets {
        if !crate::config::identifier(&spec.id) || spec.id.len() > 64 {
            checks.push(Check::error(None, "invalid_target_id"));
            continue;
        }
        let target = Some(spec.id.clone());
        if ids
            .iter()
            .filter(|id| id.eq_ignore_ascii_case(&spec.id))
            .count()
            > 1
        {
            checks.push(Check::error(target, "duplicate_target_id"));
            continue;
        }
        let invalid = match &spec.adapter {
            SettingsKind::Steam { legacy } => {
                let profile = if *legacy {
                    dir.to_path_buf()
                } else {
                    dir.join("targets").join(&spec.id)
                };
                if profile.join("steam.json").is_file() {
                    "steam_profile_invalid"
                } else {
                    "steam_profile_missing"
                }
            }
            SettingsKind::Folder { directory } => {
                if directory.is_absolute() && directory.is_dir() {
                    "folder_overlap"
                } else {
                    "folder_unavailable"
                }
            }
        };
        match route(dir, spec) {
            Ok(r) => routes.push(r),
            Err(_) => checks.push(Check::error(target, invalid)),
        }
    }
    for route in &routes {
        let target = &route.target;
        let id = Some(target.id.clone());
        if (Catalog {
            version: 1,
            targets: vec![target.clone()],
        })
        .validate()
        .is_err()
        {
            checks.push(Check::error(id, "invalid_target"));
            continue;
        }
        if routes
            .iter()
            .any(|other| other.target.id != target.id && other.target.scope() == target.scope())
        {
            checks.push(Check::error(id, "duplicate_scope"));
            continue;
        }
        if catalog
            .as_ref()
            .is_some_and(|c| !c.targets.contains(target))
        {
            checks.push(Check::error(id, "catalog_mismatch"));
            continue;
        }
        let result = match &route.adapter {
            Adapter::Folder(path) if probe => probe_folder(path)
                .map(|_| None)
                .map_err(|_| "folder_probe_failed"),
            Adapter::Folder(_) => Ok(None),
            Adapter::Steam(adapter) => adapter.check(),
        };
        checks.push(match result {
            Ok(code) => Check {
                target: id,
                code: code.unwrap_or("ok"),
                ok: true,
            },
            Err(code) => Check::error(id, code),
        });
    }
    if let Some(catalog) = catalog {
        for target in catalog.targets {
            if !ids.contains(&target.id) {
                checks.push(Check::error(Some(target.id), "local_target_missing"));
            }
        }
    }
    checks
}

pub(in crate::cli) fn run(dir: &Path, probe: bool, catalog: Option<&Path>) -> Result<()> {
    let checks = inspect(dir, probe, catalog);
    let ok = checks.iter().all(|c| c.ok);
    println!(
        "{}",
        serde_json::json!({"version":1,"ok":ok,"checks":checks})
    );
    ensure!(ok, "deployment preflight failed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn app_branch_conflict_is_fatal_even_for_runtime_routes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let config = |app, depot, project| {
            json!({
                "app_id":app, "depot_id":depot, "branch":"qa", "private_beta":true,
                "project":project, "steamcmd":"offline"
            })
            .to_string()
        };
        let nested = dir.join("targets").join("store");
        fs::create_dir_all(&nested)?;
        fs::write(dir.join("steam.json"), config(432, 433, "tide"))?;
        fs::write(nested.join("steam.json"), config(432, 999, "other"))?;
        fs::write(dir.join("deploy.json"), json!({
            "version":1,
            "targets":[
                {"project":"tide","id":"legacy","label":"A","adapter":{"provider":"steam","legacy":true}},
                {"project":"other","id":"store","label":"B","adapter":{"provider":"steam"}}
            ]
        }).to_string())?;
        for strict in [false, true] {
            let err = super::super::routes(dir, strict)
                .err()
                .expect("expected conflict");
            assert!(err.to_string().contains("duplicate publication scope"));
        }
        fs::write(nested.join("steam.json"), config(987, 999, "other"))?;
        let routes = super::super::routes(dir, false)?;
        assert_eq!(routes.len(), 2);
        let mut catalog = super::super::catalog(&routes);
        for destination in [
            "App 987 / Depot 999 / public",
            "App 0987 / Depot 999 / qa",
            "App 987 / Depot 0 / qa",
            "unstructured",
        ] {
            catalog.targets[1].destination = destination.into();
            assert!(catalog.validate().is_err());
        }
        Ok(())
    }
}
