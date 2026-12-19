//! The model only supplies jobs. Keep local sources, isolation and parameters.
//! An authenticated preview binds exact bytes, file, project and expiry.
use super::*;
use crate::server::ai;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::{
    io::Write,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Question {
    question: String,
    #[serde(default)]
    yaml: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Preview {
    before: String,
    after: String,
    expires: u64,
    signature: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Decision {
    preview: Preview,
    confirm: bool,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn ticket(app: &App, project: &Project, proposal: &Preview) -> Result<Hmac<Sha256>, Error> {
    let mut mac = Hmac::<Sha256>::new_from_slice(app.admin.as_bytes()).expect("HMAC key");
    mac.update(
        &serde_json::to_vec(&(
            "smelter/proposal/v1",
            &project.name,
            &project.file,
            &proposal.before,
            &proposal.after,
            proposal.expires,
        ))
        .map_err(anyhow::Error::from)?,
    );
    Ok(mac)
}
fn prepare(project: &Project, after: &str) -> Result<tempfile::NamedTempFile> {
    let mut temp = tempfile::NamedTempFile::new_in(
        project
            .file
            .parent()
            .ok_or_else(|| anyhow::anyhow!("no parent"))?,
    )?;
    temp.write_all(after.as_bytes())?;
    temp.as_file().sync_all()?;
    let plan = crate::config::preview(temp.path())?;
    ensure!(
        !plan.has_extensions(),
        "extensions require manual configuration"
    );
    ensure!(
        !plan.jobs.values().any(|j| j.publish),
        "publish is not allowed"
    );
    Ok(temp)
}
fn merge(before: &str, generated: &str) -> Result<String> {
    use serde_yaml_ng as yaml;
    let mut current: yaml::Value = yaml::from_str(before)?;
    let draft: yaml::Value = yaml::from_str(generated)?;
    ensure!(
        current.get("jobs").is_some_and(|j| j.is_mapping()),
        "inline projects only"
    );
    current["jobs"] = draft["jobs"].clone();
    Ok(yaml::to_string(&current)?)
}

pub(super) async fn ask(
    State(app): State<Shared>,
    Extension(role): Extension<Role>,
    Id(id): Id<String>,
    Json(input): Json<Question>,
) -> Result<Json<Value>, Error> {
    if input.yaml && role != Role::Admin {
        return Err(FORBIDDEN);
    }
    let Json(report) = report(State(app.clone()), Id(id.clone())).await?;
    let project = report["project"]
        .as_str()
        .and_then(|name| app.access.projects.get(name));
    if input.yaml && project.is_none_or(|p| p.publish) {
        return Err(FORBIDDEN);
    }
    let ai::Answer {
        hypothesis,
        yaml,
        remaining_requests,
    } = app
        .model
        .ask(&id, &report, &input.question, input.yaml)
        .await?;
    let mut result = json!({"hypothesis":hypothesis,"remaining_requests":remaining_requests});
    if let Some(yaml) = yaml {
        let project = project.ok_or(FORBIDDEN)?;
        let before = fs::read_to_string(&project.file)?;
        let after = merge(&before, &yaml).map_err(|_| INVALID)?;
        if before.len() > 256 * 1024 || after.len() > 256 * 1024 {
            return Err(INVALID);
        }
        prepare(project, &after).map_err(|_| INVALID)?;
        let mut proposal = Preview {
            before,
            after,
            expires: now() + 600,
            signature: String::new(),
        };
        proposal.signature = hex::encode(ticket(&app, project, &proposal)?.finalize().into_bytes());
        result["preview"] = json!(proposal);
    }
    Ok(Json(result))
}

pub(super) async fn apply(
    State(app): State<Shared>,
    Extension(role): Extension<Role>,
    Id(name): Id<String>,
    Json(input): Json<Decision>,
) -> Result<Json<Value>, Error> {
    if role != Role::Admin || !input.confirm {
        return Err(FORBIDDEN);
    }
    let project = app
        .access
        .projects
        .get(&name)
        .filter(|p| !p.publish)
        .ok_or(FORBIDDEN)?;
    let p = input.preview;
    let signature = hex::decode(&p.signature).map_err(|_| FORBIDDEN)?;
    ticket(&app, project, &p)?
        .verify_slice(&signature)
        .map_err(|_| FORBIDDEN)?;
    let _guard = app.access.changes.lock().await;
    let temp = prepare(project, &p.after).map_err(|_| INVALID)?;
    if now() >= p.expires
        || !project.file.symlink_metadata()?.is_file()
        || fs::read_to_string(&project.file)? != p.before
    {
        return Err(Error(
            StatusCode::CONFLICT,
            "preview expired or file changed, generate a fresh preview",
        ));
    }
    temp.as_file()
        .set_permissions(project.file.metadata()?.permissions())?;
    temp.persist(&project.file)
        .map_err(|e| Error::from(e.error))?;
    Ok(Json(json!({"applied":true,"sha256":digest(&p.after)})))
}
