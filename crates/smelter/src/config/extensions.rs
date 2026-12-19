//! Only the server can bind a registered project's logical IDs to local code.
use super::{Problem, Result, ensure};
use anyhow::Context;
use smelter_protocol::{
    EXTENSION_WIRE, Job, Plan, Source, StepSpec,
    extensions::{self as ext, Identity},
    local,
};
use std::path::Path;

pub(super) fn valid_id(id: &str) -> bool {
    id.len() <= 96
        && id.contains('.')
        && id.split('.').all(|part| {
            part.starts_with(|c: char| c.is_ascii_lowercase())
                && part.bytes().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_')
                })
        })
}

pub(super) fn validate_source(src: &Source) -> Result<()> {
    ensure!(
        src.extension.as_deref().is_some_and(valid_id)
            && local::name(&src.url)
            && local::token(&src.branch),
        "expected source extension, local name and ref"
    );
    ensure!(
        !src.lfs
            && !src.submodules
            && src.sparse.is_empty()
            && src.patches.is_empty()
            && src.pr.is_none()
            && src.include.is_empty()
            && src.exclude.is_empty()
            && src.stream.is_none()
            && src.shelf.is_none(),
        "unexpected VCS options"
    );
    Ok(())
}

pub(super) fn validate_revision(src: &Source) -> Result<()> {
    if let Some(binding) = &src.provider {
        ensure!(
            local::snapshot_binding(binding).is_some() && local::snapshot_revision(&src.revision),
            "expected a frozen snapshot provider and index"
        );
    }
    ensure!(
        local::revision(&src.revision)
            && src.tree_sha256.len() == 64
            && src
                .tree_sha256
                .bytes()
                .all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f')),
        "expected immutable source revision and tree digest"
    );
    Ok(())
}

pub(super) fn validate_step(job: &Job, step: &StepSpec) -> Result<()> {
    ensure!(
        valid_id(&step.extension) && local::name(&step.recipe),
        "invalid step"
    );
    ensure!(
        job.command.is_empty() && !job.publish && !job.safe_retry,
        "extension steps cannot run commands, publish or automatically retry"
    );
    ensure!(
        job.inputs.len() == 1
            && (1..=16).contains(&job.artifacts.len())
            && job.artifacts.iter().all(|n| local::name(n)),
        "expected one input and named outputs"
    );
    Ok(())
}

/// Use the same version for every occurrence of an ID in the snapshot.
pub fn pin_extensions(data: &Path, plan: &mut Plan, project: &str) -> Result<()> {
    if !plan.has_extensions() {
        return Ok(());
    }
    let registry =
        ext::Snapshot::load(data).context(Problem("extension_unavailable", "extension"))?;
    let bind = |id: &str, kind: &str| -> Result<Identity> {
        registry
            .active(id, kind)
            .context(Problem("extension_unavailable", "extension"))
    };
    plan.extension_wire = Some(EXTENSION_WIRE);
    for source in &mut plan.sources {
        if let Some(id) = &source.extension {
            source.pin = Some(bind(id, "source")?);
        }
    }
    for job in plan.jobs.values_mut() {
        if let Some(step) = &mut job.step {
            step.pin = Some(bind(&step.extension, "step")?);
        }
        if let Some(report) = &mut job.report {
            report.pin = Some(bind(&report.extension, "report")?);
        }
    }
    if missing_pin(Some(&registry), plan)?.is_some() {
        anyhow::bail!(Problem("extension_unavailable", "extension"));
    }
    // Execution must check the live registry again, including revocations.
    drop(registry);
    for source in &mut plan.sources {
        if source.extension.is_some() {
            local::resolve(data, source, project)
                .context(Problem("extension_resolution", "sources.extension"))?;
        }
    }
    Ok(())
}

fn visit(plan: &Plan, mut check: impl FnMut(&Identity, &str) -> Result<()>) -> Result<()> {
    ensure!(
        plan.extension_wire == plan.has_extensions().then_some(EXTENSION_WIRE),
        "unsupported extension protocol"
    );
    let mut verify = |pin: &Option<Identity>, id: &str, kind: &str, action: &str| -> Result<()> {
        let pin = pin.as_ref().context("missing extension pin")?;
        ensure!(pin.kind == kind && pin.id == id, "extension pin mismatch");
        check(pin, action)
    };
    for source in &plan.sources {
        if let Some(id) = &source.extension {
            verify(&source.pin, id, "source", "resolve")?;
            verify(&source.pin, id, "source", "sync")?;
        }
    }
    for job in plan.jobs.values() {
        if let Some(step) = &job.step {
            verify(&step.pin, &step.extension, "step", "run")?;
        }
        if let Some(report) = &job.report {
            verify(&report.pin, &report.extension, "report", "parse")?;
        }
    }
    Ok(())
}

pub(super) fn validate_pins(plan: &Plan) -> Result<()> {
    visit(plan, |pin, _| pin.validate())
}

/// Return only a pin from this saved plan. Registry contents, paths and
/// filesystem errors must never be exposed to a caller checking availability.
pub fn unavailable_pin(data: &Path, plan: &Plan) -> Result<Option<Identity>> {
    let registry = plan
        .has_extensions()
        .then(|| ext::Snapshot::load(data).ok())
        .flatten();
    missing_pin(registry.as_ref(), plan)
}

fn missing_pin(registry: Option<&ext::Snapshot>, plan: &Plan) -> Result<Option<Identity>> {
    let mut missing = None;
    let mut checked = std::collections::BTreeSet::new();
    visit(plan, |pin, action| {
        if missing.is_none()
            && checked.insert((pin.clone(), action.to_owned()))
            && registry.is_none_or(|snapshot| snapshot.check(pin, action).is_err())
        {
            missing = Some(pin.clone());
        }
        Ok(())
    })?;
    Ok(missing)
}
