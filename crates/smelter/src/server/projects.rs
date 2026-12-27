//! Registered entry points are owned by the operator. Automation never supplies
//! a shell command, a checkout address, or a filename to the server.
use super::{
    App, Error, Id, MISSING, RetryOptions, Shared, diagnostics, digest, secret, write_private,
};
use anyhow::{Result, ensure};
use axum::{
    Extension, Json, Router,
    extract::{Query, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use smelter_protocol::{Pipeline, Plan};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

mod actions;
mod inventory;
pub(super) use inventory::overview;
mod proposals;
mod validation;
pub(crate) use validation::check_projects;
pub(super) use validation::valid_registry;
pub(super) const FORBIDDEN: Error = Error(StatusCode::FORBIDDEN, "insufficient permission");
const LIMIT: Error = Error(
    StatusCode::TOO_MANY_REQUESTS,
    "three attempts already submitted",
);
const INVALID: Error = Error(
    StatusCode::UNPROCESSABLE_ENTITY,
    "invalid or unavailable project",
);
const CONFIRM: Error = Error(
    StatusCode::CONFLICT,
    "publication requires explicit confirmation",
);

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Role {
    Reader,
    Operator,
    Publisher,
    Admin,
}

#[derive(Default)]
pub(super) struct Access {
    operator: String,
    publisher: String,
    projects: BTreeMap<String, Project>,
    changes: tokio::sync::Mutex<()>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    projects: Vec<Project>,
}

/// Read the registry without loading or creating any role credentials.
/// YAML and source resolution remain the job of check-projects.
pub(crate) fn registry_names(bytes: &[u8]) -> Option<std::collections::HashSet<String>> {
    let registry: Registry = serde_json::from_slice(bytes).ok()?;
    let mut names = std::collections::HashSet::new();
    for p in registry.projects {
        if !crate::config::identifier(&p.name) || !names.insert(p.name) {
            return None;
        }
    }
    Some(names)
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Project {
    name: String,
    #[serde(skip_serializing)]
    file: PathBuf,
    #[serde(default)]
    publish: bool,
}

impl Access {
    pub(super) fn project_names(&self) -> impl Iterator<Item = &String> {
        self.projects.keys()
    }

    pub(super) fn registered(&self, name: &str) -> bool {
        self.projects.contains_key(name)
    }

    pub(super) fn load(dir: &Path, admin: &str, reader: &str) -> Result<Self> {
        let read = |name: &str| -> Result<String> {
            let path = dir.join(name);
            if !path.try_exists()? {
                write_private(&path, &secret())?;
            }
            let key = fs::read_to_string(path)?;
            let key = key.trim();
            ensure!(
                key.len() >= 32 && key != admin && key != reader,
                "invalid {name}"
            );
            Ok(digest(key))
        };
        let operator = read("operator.token")?;
        let publisher = read("publisher.token")?;
        ensure!(operator != publisher, "duplicate role credentials");
        let mut projects = BTreeMap::new();
        let path = dir.join("projects.json");
        if path.try_exists()? {
            let config: Registry = serde_json::from_slice(&fs::read(path)?)?;
            let mut paths = std::collections::HashSet::new();
            for mut project in config.projects {
                project.resolve_file(dir, &mut paths)?;
                ensure!(
                    projects.insert(project.name.clone(), project).is_none(),
                    "duplicate project name"
                );
            }
        }
        Ok(Self {
            operator,
            publisher,
            projects,
            ..Default::default()
        })
    }
    pub(super) fn role(&self, key: &str) -> Option<Role> {
        if key == self.operator {
            Some(Role::Operator)
        } else if key == self.publisher {
            Some(Role::Publisher)
        } else {
            None
        }
    }
    pub(super) fn is_role_token(&self, key: &str) -> bool {
        self.role(key).is_some()
    }
}

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/access", get(access))
        .route("/projects", get(list))
        .route("/projects/{name}/start", post(start))
        .route("/runs/{id}/actions", get(actions::for_run))
        .route("/runs/{id}/diagnostics", get(report))
        .route(
            "/runs/{id}/errors",
            get(|a: State<Shared>, id: Id<String>| slice(a, id, "errors")),
        )
        .route(
            "/runs/{id}/changes",
            get(|a: State<Shared>, id: Id<String>| slice(a, id, "changes")),
        )
        .route(
            "/runs/{id}/metrics",
            get(|a: State<Shared>, id: Id<String>| slice(a, id, "metrics")),
        )
        .route(
            "/runs/{id}/tests",
            get(|a: State<Shared>, id: Id<String>| slice(a, id, "tests")),
        )
        .route("/runs/{id}/ask", post(proposals::ask))
        .route("/projects/{name}/apply", post(proposals::apply))
}

async fn access(State(app): State<Shared>, Extension(role): Extension<Role>) -> Json<Value> {
    Json(json!({"role":role,"ai":app.model.enabled()}))
}
async fn list(State(app): State<Shared>) -> Json<Value> {
    Json(json!(app.access.projects.values().collect::<Vec<_>>()))
}

async fn report(State(app): State<Shared>, Id(id): Id<String>) -> Result<Json<Value>, Error> {
    let mut report = diagnostics::report(&app.store, &id).await?.ok_or(MISSING)?;
    report["project"] = json!(
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT project FROM runs LEFT JOIN pipelines USING(pipeline_id) WHERE run_id=?"
        )
        .bind(id)
        .fetch_one(&app.store.pool)
        .await
        .map_err(anyhow::Error::from)?
    );
    Ok(Json(report))
}
async fn slice(app: State<Shared>, id: Id<String>, key: &str) -> Result<Json<Value>, Error> {
    let Json(mut data) = report(app, id).await?;
    if let Some(fields) = data.as_object_mut() {
        fields.retain(|k, _| {
            k == key || matches!(k.as_str(), "run_id" | "baseline_run_id" | "truncated")
        });
    }
    Ok(Json(data))
}

pub(super) struct Permission {
    project: Option<String>,
    pub(super) publishing: bool,
    root: Option<String>,
}

pub(super) async fn permission(app: &App, role: Role, id: &str) -> Result<Permission, Error> {
    let (project, mut publishing, root) = sqlx::query_as::<_, (Option<String>, bool, String)>(
        "SELECT p.project,coalesce(s.publishing,0),coalesce(s.root,p.pipeline_id)
         FROM pipelines p LEFT JOIN submissions s USING(pipeline_id) WHERE p.pipeline_id=?",
    )
    .bind(id)
    .fetch_optional(&app.store.pool)
    .await
    .map_err(anyhow::Error::from)?
    .ok_or(MISSING)?;
    let policy = project
        .as_ref()
        .and_then(|name| app.access.projects.get(name));
    if role == Role::Reader || (role != Role::Admin && policy.is_none()) {
        return Err(FORBIDDEN);
    }
    if let Some(p) = policy {
        if role != Role::Admin && publishing && !p.publish {
            return Err(FORBIDDEN);
        }
        publishing |= p.publish;
    }
    if publishing && role == Role::Operator {
        return Err(FORBIDDEN);
    }
    Ok(Permission {
        project,
        publishing,
        root: Some(root),
    })
}

async fn start(
    State(app): State<Shared>,
    Extension(role): Extension<Role>,
    Id(name): Id<String>,
    Query(options): Query<RetryOptions>,
) -> Result<Json<Pipeline>, Error> {
    let project = app
        .access
        .projects
        .get(&name)
        .ok_or(Error(StatusCode::NOT_FOUND, "unknown project"))?;
    if project.publish {
        if role == Role::Operator {
            return Err(FORBIDDEN);
        }
        if !options.confirm_publish {
            return Err(CONFIRM);
        }
    }
    let file = project.file.clone();
    let publish = project.publish;
    let data = app.store.logs.parent().ok_or(INVALID)?.to_owned();
    let project_name = name.clone();
    let plan = tokio::task::spawn_blocking(move || {
        validation::plan(&data, &file, publish, true, &project_name)
    })
    .await
    .map_err(anyhow::Error::from)?
    .map_err(|issue| issue.http())?;
    schedule(
        &app,
        role,
        plan,
        Permission {
            project: Some(name),
            publishing: project.publish,
            root: None,
        },
        options.confirm_migration.unwrap_or(true),
    )
    .await
}

pub(super) async fn schedule(
    app: &App,
    role: Role,
    plan: Plan,
    access: Permission,
    allow_migration: bool,
) -> Result<Json<Pipeline>, Error> {
    enqueue(app, role, plan, access, allow_migration, None).await
}

pub(super) async fn managed(
    app: &App,
    name: &str,
    prior: Option<&str>,
    ticket: &super::psina::Ticket,
) -> Result<Json<Pipeline>, Error> {
    let project = app.access.projects.get(name).ok_or(FORBIDDEN)?;
    if project.publish {
        return Err(FORBIDDEN);
    }
    let role = Role::Operator;
    let (plan, access) = if let Some(id) = prior {
        let access = permission(app, role, id).await?;
        let saved = app.store.pipeline(id).await?.ok_or(MISSING)?;
        if access.project.as_deref() != Some(name) || !saved.status.is_terminal() {
            return Err(FORBIDDEN);
        }
        (saved.plan, access)
    } else {
        let data = app.store.logs.parent().ok_or(INVALID)?.to_owned();
        let file = project.file.clone();
        let key = name.to_owned();
        let plan =
            tokio::task::spawn_blocking(move || validation::plan(&data, &file, false, true, &key))
                .await
                .map_err(anyhow::Error::from)?
                .map_err(|issue| issue.http())?;
        (
            plan,
            Permission {
                project: Some(name.into()),
                publishing: false,
                root: None,
            },
        )
    };
    if plan.engine.is_some()
        || plan
            .jobs
            .values()
            .any(|job| job.publish || job.accelerator.is_some())
    {
        return Err(FORBIDDEN);
    }
    enqueue(app, role, plan, access, false, Some(ticket)).await
}

async fn enqueue(
    app: &App,
    role: Role,
    plan: Plan,
    access: Permission,
    allow_migration: bool,
    ticket: Option<&super::psina::Ticket>,
) -> Result<Json<Pipeline>, Error> {
    crate::config::validate(&plan).map_err(|_| INVALID)?;
    let (missing, _registry_guard) = actions::pins(app, &plan, true).await?;
    if missing.is_some() {
        return Err(Error(
            StatusCode::CONFLICT,
            "pinned extension unavailable or disabled. Restore the exact version and SHA-256 from the saved plan",
        ));
    }
    let mut tx = app.store.pool.begin().await.map_err(anyhow::Error::from)?;
    if actions::chain_full(&mut tx, &access).await? {
        return Err(LIMIT);
    }
    let pipeline = app
        .store
        .submit_project(&mut tx, plan, access.project.as_deref(), allow_migration)
        .await
        .map_err(|e| super::migration_error(&e).unwrap_or(INVALID))?;
    let (snapshot, full) = actions::snapshot(&mut tx, role, &access, &pipeline.plan).await?;
    if full {
        return Err(LIMIT);
    }
    sqlx::query("INSERT INTO submissions(pipeline_id,root,snapshot,publishing) VALUES(?,?,?,?)")
        .bind(&pipeline.pipeline_id)
        .bind(access.root.as_ref().unwrap_or(&pipeline.pipeline_id))
        .bind(snapshot)
        .bind(access.publishing)
        .execute(&mut *tx)
        .await
        .map_err(anyhow::Error::from)?;
    if let Some(ticket) = ticket {
        ticket.record(&mut tx, &pipeline.pipeline_id).await?;
    }
    tx.commit().await.map_err(anyhow::Error::from)?;
    app.changes.send_replace(());
    Ok(Json(pipeline))
}
