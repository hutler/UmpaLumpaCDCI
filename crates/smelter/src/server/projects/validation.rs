//! Offline diagnostics and the same preflight used for registered starts.
//! Only known categories, project identifiers and locations leave this module.
use super::{Error, Project, Registry, StatusCode};
use crate::config::{self, Problem};
use anyhow::{Result, ensure};
use serde::Serialize;
use smelter_protocol::Plan;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

impl Project {
    pub(super) fn resolve_file(&mut self, dir: &Path, paths: &mut HashSet<PathBuf>) -> Result<()> {
        ensure!(config::identifier(&self.name), "invalid project name");
        let path = dir.join(&self.file);
        ensure!(
            path.symlink_metadata()?.is_file(),
            "expected a regular project YAML file"
        );
        self.file = path.canonicalize()?;
        ensure!(
            matches!(
                self.file.extension().and_then(|ext| ext.to_str()),
                Some("yaml" | "yml")
            ) && paths.insert(self.file.clone()),
            "expected distinct project YAML files"
        );
        Ok(())
    }
}

#[derive(Serialize, Debug)]
pub(super) struct Issue {
    code: &'static str,
    field: &'static str,
    line: Option<usize>,
    column: Option<usize>,
}

impl Issue {
    fn new(code: &'static str, field: &'static str) -> Self {
        Self {
            code,
            field,
            line: None,
            column: None,
        }
    }

    fn from_config(err: anyhow::Error) -> Self {
        if let Some(p) = err.downcast_ref::<Problem>() {
            return Self::new(p.0, p.1);
        }
        if let Some(y) = err.downcast_ref::<serde_yaml_ng::Error>() {
            let mut issue = Self::new("yaml", "project");
            if let Some(pos) = y.location() {
                issue.line = Some(pos.line());
                issue.column = Some(pos.column());
            }
            return issue;
        }
        if err.downcast_ref::<std::io::Error>().is_some() {
            return Self::new("missing_or_unreadable_file", "file");
        }
        Self::new("schema", "project")
    }

    pub(super) fn http(&self) -> Error {
        let msg = match self.code {
            "publish_policy" => {
                return Error(
                    StatusCode::FORBIDDEN,
                    "project publication policy mismatch. Contact administrator",
                );
            }
            "yaml" => "invalid YAML. Ask administrator to run check-projects",
            "dependency_cycle" => "dependency cycle. Ask administrator to check jobs.needs",
            "missing_dependency" => "missing job. Ask administrator to check jobs.needs",
            "missing_or_unreadable_file" => {
                "project file unavailable. Ask administrator to run check-projects"
            }
            "extension_unavailable" => {
                "project extension unavailable. Ask administrator to check installed versions"
            }
            "extension_configuration" => "invalid project extension configuration",
            "accelerator_policy" => {
                "invalid accelerator policy. Ask administrator to check jobs.accelerator"
            }
            "git_resolution" | "lode_resolution" | "extension_resolution" => {
                "source revision unavailable. Ask administrator to run check-projects --resolve"
            }
            "git_configuration" | "lode_configuration" => {
                "invalid source configuration. Ask administrator to run check-projects"
            }
            _ => "invalid project configuration. Ask administrator to run check-projects",
        };
        Error(StatusCode::UNPROCESSABLE_ENTITY, msg)
    }
}

pub(super) fn plan(
    data: &Path,
    file: &Path,
    publish: bool,
    resolve: bool,
    project: &str,
) -> Result<Plan, Issue> {
    let mut plan = config::preview(file).map_err(Issue::from_config)?;
    if !publish && plan.jobs.values().any(|j| j.publish) {
        return Err(Issue::new("publish_policy", "jobs.publish"));
    }
    if resolve {
        config::pin_extensions(data, &mut plan, project).map_err(Issue::from_config)?;
        config::resolve_plan(plan).map_err(Issue::from_config)
    } else {
        Ok(plan)
    }
}

#[derive(Serialize)]
struct Record {
    project: String,
    issue: Option<Issue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    requires_schema: Option<i64>,
}

fn inspect(dir: &Path, resolve: bool) -> Vec<Record> {
    let registry = fs::read(dir.join("projects.json"));
    let registry = match registry {
        Ok(bytes) => serde_json::from_slice::<Registry>(&bytes).map_err(|e| Issue {
            code: "invalid_registry",
            field: "projects.json",
            line: Some(e.line()),
            column: Some(e.column()),
        }),
        Err(_) => Err(Issue::new("missing_or_unreadable_file", "projects.json")),
    };
    let registry = match registry {
        Ok(r) => r,
        Err(issue) => {
            return vec![Record {
                project: "<registry>".into(),
                issue: Some(issue),
                requires_schema: None,
            }];
        }
    };
    let mut names = HashSet::new();
    let mut paths = HashSet::new();
    registry
        .projects
        .into_iter()
        .enumerate()
        .map(|(i, mut project)| {
            let valid = config::identifier(&project.name);
            let mut requires_schema = None;
            let issue = if !valid || !names.insert(project.name.clone()) {
                Some(Issue::new("invalid_or_duplicate_name", "projects.name"))
            } else if project.resolve_file(dir, &mut paths).is_err() {
                Some(Issue::new("invalid_or_duplicate_file", "projects.file"))
            } else {
                match plan(dir, &project.file, project.publish, resolve, &project.name) {
                    Ok(plan) => {
                        if plan.jobs.values().any(|j| j.accelerator.is_some()) {
                            requires_schema = Some(10);
                        }
                        None
                    }
                    Err(issue) => Some(issue),
                }
            };
            Record {
                project: if valid {
                    project.name
                } else {
                    format!("projects[{i}]")
                },
                issue,
                requires_schema,
            }
        })
        .collect()
}

pub(in crate::server) fn valid_registry(dir: &Path) -> bool {
    inspect(dir, false).iter().all(|p| p.issue.is_none())
}

async fn current_schema(dir: &Path) -> Option<i64> {
    let path = dir.join("smelter.db");
    if !path.is_file() {
        return None;
    }
    let guard = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join("server.lock"))
        .ok()?;
    if guard.try_lock().is_ok() {
        return smelter_db::schema(&path, &dir.join("smelter.db-wal"))
            .await
            .ok();
    }
    // On a live server query its committed WAL view, never copy a moving DB.
    use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};
    let settings = SqliteConnectOptions::new().filename(path).read_only(true);
    let mut db = SqliteConnection::connect_with(&settings).await.ok()?;
    let version = if smelter_db::check_open(&mut db, false).await.is_ok() {
        sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut db)
            .await
            .ok()
    } else {
        None
    };
    db.close().await.ok()?;
    version
}

pub(crate) async fn check_projects(dir: &Path, resolve: bool, json: bool) -> Result<()> {
    let projects = inspect(dir, resolve);
    if std::env::var_os("SMELTER_BENCH_REGISTRY").is_some() {
        eprintln!(
            "registry_reads={}",
            smelter_protocol::extensions::registry_reads()
        );
    }
    let ok = projects.iter().all(|p| p.issue.is_none());
    let accelerated = projects.iter().any(|p| p.requires_schema.is_some());
    let schema = if accelerated {
        current_schema(dir).await
    } else {
        None
    };
    let warning = "Accelerated submission requires schema 10 even if cancelled. Verify a schema 9 backup before the first submission.";
    let warn = accelerated && schema != Some(10);
    if json {
        let mut report = serde_json::json!({"ok":ok,"resolve":resolve,"projects":projects});
        if accelerated {
            report["schema"] = schema.into();
        }
        if warn {
            report["migration_warning"] = warning.into();
        }
        println!("{report}");
    } else {
        println!(
            "{} project entries. Resolve revisions: {resolve}",
            projects.len()
        );
        for p in projects {
            match p.issue {
                Some(e) => println!(
                    "{}  {}  {}{}",
                    p.project,
                    e.code,
                    e.field,
                    e.line.map_or(String::new(), |n| format!(
                        " line {n}, column {}",
                        e.column.unwrap_or(1)
                    ))
                ),
                None => println!("{}  OK", p.project),
            }
        }
        if warn {
            println!("{warning}");
        }
    }
    ensure!(ok, "project validation failed");
    Ok(())
}
