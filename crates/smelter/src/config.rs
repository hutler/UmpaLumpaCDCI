//! Compile local YAML into a self-contained, validated plan before queueing.
//! The server only validates the resolved plan. Retries never re-read YAML.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_yaml_ng::{self as yaml, Mapping, Value};
use sha2::{Digest, Sha256};
use smelter_protocol::{EXTENSION_WIRE, Engine, Job, Plan, PullRequest, Shelf, Source, git, lode};
mod extensions;
pub use extensions::{pin_extensions, unavailable_pin};

/// A trigger may pin exactly one mount of an operator-owned project.
pub enum Pin {
    Git {
        path: String,
        url: String,
        revision: String,
        pr: Option<PullRequest>,
    },
    Lode {
        path: String,
        url: String,
        revision: u64,
        shelf: Option<Shelf>,
    },
    Schedule,
}

impl Pin {
    fn apply(self, sources: &mut [Source]) -> Result<()> {
        let mount = |path: &str| {
            sources
                .iter()
                .position(|src| src.path == path)
                .context("trigger source is not mounted")
        };
        match self {
            Self::Git {
                path,
                url,
                revision,
                pr,
            } => {
                let src = &mut sources[mount(&path)?];
                ensure!(
                    src.kind == "git"
                        && src.url.trim_end_matches(".git") == url.trim_end_matches(".git")
                        && src.pr.is_none(),
                    "unexpected Git target"
                );
                src.revision = revision;
                src.pr = pr;
            }
            Self::Lode {
                path,
                url,
                revision,
                shelf,
            } => {
                let src = &mut sources[mount(&path)?];
                ensure!(
                    src.kind == "lode"
                        && src.url.trim_end_matches('/') == url.trim_end_matches('/')
                        && src.shelf.is_none(),
                    "unexpected Lode target"
                );
                src.revision = revision.to_string();
                src.shelf = shelf;
            }
            Self::Schedule => {}
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    version: u32,
    #[serde(default)]
    parameters: BTreeMap<String, String>,
    #[serde(default)]
    sources: Vec<Source>,
    engine: Option<Engine>,
    #[serde(default)]
    isolated: bool,
    jobs: Option<BTreeMap<String, Mapping>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pipeline {
    jobs: BTreeMap<String, Mapping>,
}

fn read<T: serde::de::DeserializeOwned>(file: &Path) -> Result<T> {
    let text = fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    // Value rejects duplicate mapping keys before conversion to BTreeMap.
    let value: Value =
        yaml::from_str(&text).with_context(|| format!("reading {}", file.display()))?;
    yaml::from_value(value).with_context(|| format!("invalid schema in {}", file.display()))
}

pub fn identifier(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn include<T: serde::de::DeserializeOwned>(root: &Path, folder: &str, name: &str) -> Result<T> {
    ensure!(identifier(name), "invalid {folder} name");
    let file = root.join(folder).join(format!("{name}.yml"));
    let path = file
        .canonicalize()
        .with_context(|| format!("cannot open {folder}/{name}.yml"))?;
    ensure!(path.starts_with(root), "include outside project directory");
    read(&path)
}

fn expand(value: &str, params: &BTreeMap<String, String>) -> Result<String> {
    // One pass over each argument. Never split, shell-evaluate or re-expand values.
    let mut out = String::new();
    let mut rest = value;
    while let Some((prefix, placeholder)) = rest.split_once("${") {
        let (key, tail) = placeholder.split_once('}').context("unclosed parameter")?;
        out.push_str(prefix);
        out.push_str(
            params
                .get(key)
                .with_context(|| format!("unknown parameter {key}"))?,
        );
        rest = tail;
    }
    out.push_str(rest);
    Ok(out)
}

pub fn load(file: &Path, name: Option<&str>, params: &[String]) -> Result<Plan> {
    triggered(file, name, params, Pin::Schedule)
}

pub fn triggered(file: &Path, name: Option<&str>, params: &[String], pin: Pin) -> Result<Plan> {
    resolve_plan(compile(file, name, params, pin)?)
}

/// Safe context for diagnostics. Never forward a provider's raw error to clients.
#[derive(Debug)]
pub struct Problem(pub &'static str, pub &'static str);
impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.0, self.1)
    }
}

pub fn resolve_plan(mut plan: Plan) -> Result<Plan> {
    ensure!(
        !plan.has_extensions() || plan.extension_wire == Some(EXTENSION_WIRE),
        "extensions require a server-managed project"
    );
    for source in &mut plan.sources {
        if !source.revision.is_empty() {
            continue;
        }
        source.revision = match source.kind.as_str() {
            "git" => git::resolve(source).context(Problem("git_resolution", "sources.git"))?,
            "lode" => lode::resolve(source).context(Problem("lode_resolution", "sources.lode"))?,
            _ => bail!("unknown source type"),
        };
    }
    plan.config_hash = hash(&plan)?;
    validate(&plan)?;
    Ok(plan)
}

/// Check a single-file proposal without allowing model output to trigger any VCS calls.
pub fn preview(file: &Path) -> Result<Plan> {
    compile(file, None, &[], Pin::Schedule)
}

pub fn accelerator_id(file: &Path, name: Option<&str>, params: &[String]) -> Result<String> {
    let plan = compile(file, name, params, Pin::Schedule)?;
    ensure!(
        plan.jobs.values().any(|j| j.accelerator.is_some()),
        "no accelerator in this pipeline"
    );
    Ok(smelter_protocol::accelerator_project(&plan.sources))
}

fn compile(file: &Path, name: Option<&str>, params: &[String], pin: Pin) -> Result<Plan> {
    let file = file
        .canonicalize()
        .with_context(|| format!("cannot open {}", file.display()))?;
    let root = file.parent().context("missing project directory")?;
    let Project {
        version,
        mut parameters,
        mut sources,
        engine,
        isolated,
        jobs,
    } = read(&file)?;
    ensure!(
        sources.iter().all(|s| s.revision.is_empty()
            && s.tree_sha256.is_empty()
            && s.pin.is_none()
            && matches!(s.provider.as_deref(), None | Some("snapshot"))),
        "source pins are assigned by the resolver"
    );
    ensure!(
        engine
            .as_ref()
            .is_none_or(|e| e.run_id.is_empty() && e.sha256.is_empty()),
        "engine run and digest are assigned by the server"
    );
    pin.apply(&mut sources)?;
    let isolated = isolated || sources.iter().any(|s| s.shelf.is_some() || s.pr.is_some());
    ensure!(version == 1, "unsupported project version {version}");
    let mut overridden = BTreeSet::new();
    for param in params {
        let (key, value) = param
            .split_once('=')
            .context("expected --param NAME=VALUE")?;
        ensure!(overridden.insert(key), "duplicate override {key}");
        *parameters
            .get_mut(key)
            .with_context(|| format!("unknown parameter {key}"))? = value.to_owned();
    }
    let composite = jobs.is_none();
    let definitions = if let Some(inline) = jobs {
        ensure!(
            name.is_none(),
            "--name is only valid for a project with pipelines/"
        );
        inline
    } else {
        include::<Pipeline>(root, "pipelines", name.unwrap_or("default"))?.jobs
    };
    let mut jobs = BTreeMap::new();
    for (id, mut fields) in definitions {
        if let Some(template) = fields.remove("template") {
            ensure!(composite, "templates require a project with pipelines/");
            let mut defaults: Mapping = include(
                root,
                "templates",
                template.as_str().context("expected template name")?,
            )?;
            defaults.extend(fields);
            fields = defaults;
        }
        ensure!(
            !fields.contains_key("step") || !fields.contains_key("command"),
            "job {id} cannot contain both step and command"
        );
        let mut job: Job = yaml::from_value(Value::Mapping(fields))
            .with_context(|| format!("invalid job {id}"))?;
        ensure!(
            job.step.iter().all(|s| s.pin.is_none()) && job.report.iter().all(|r| r.pin.is_none()),
            "extension pins are assigned by the resolver"
        );
        for argument in &mut job.command {
            *argument = expand(argument, &parameters)?;
        }
        jobs.insert(id, job);
    }
    let plan = Plan {
        version,
        engine,
        isolated,
        sources,
        jobs,
        parameters,
        extension_wire: None,
        config_hash: String::new(),
    };
    validate_schema(&plan)?;
    Ok(plan)
}

fn hash(plan: &Plan) -> Result<String> {
    // Order-independent for named jobs and parameters. Moving a branch does
    // not change the configuration hash. Its resolved revision lives separately.
    let mut normalized = plan.clone();
    normalized.config_hash.clear();
    if let Some(engine) = &mut normalized.engine {
        engine.run_id.clear();
        engine.sha256.clear();
    }
    for src in &mut normalized.sources {
        src.revision.clear();
        src.tree_sha256.clear();
    }
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&normalized)?)
    ))
}

pub fn validate(plan: &Plan) -> Result<()> {
    validate_schema(plan)?;
    extensions::validate_pins(plan)?;
    for src in &plan.sources {
        let r = &src.revision;
        if let Some(pr) = &src.pr {
            ensure!(*r == pr.head, "PR checkout must match its head");
        }
        match src.kind.as_str() {
            "git" => ensure!(
                matches!(r.len(), 40 | 64) && r.bytes().all(|b| b.is_ascii_hexdigit()),
                "expected full Git object ID"
            ),
            "lode" => ensure!(
                r.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == *r),
                "invalid Lode revision"
            ),
            "extension" => extensions::validate_revision(src)?,
            _ => bail!("unknown source type"),
        }
    }
    ensure!(
        hash(plan)? == plan.config_hash,
        "configuration hash mismatch"
    );
    Ok(())
}

fn relative(path: &str) -> Result<()> {
    ensure!(
        !path
            .chars()
            .any(|c| c.is_control() || "\\:*?\"<>|".contains(c)),
        "invalid workspace path {path:?}"
    );
    for part in path.split('/') {
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "NUL" | "PRN" | "AUX")
            || ["COM", "LPT"].iter().any(|prefix| {
                stem.strip_prefix(prefix)
                    .is_some_and(|s| s.len() == 1 && s.as_bytes()[0].is_ascii_digit())
            });
        ensure!(
            !device && !part.is_empty() && !part.ends_with(['.', ' ']),
            "invalid workspace path {path:?}"
        );
    }
    Ok(())
}

fn disjoint<'a>(paths: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let mut keys = BTreeSet::new();
    for path in paths {
        relative(path)?;
        ensure!(
            keys.insert(format!("{}/", path.to_lowercase())),
            "duplicate workspace path {path}"
        );
    }
    // A descendant immediately follows its parent in the sorted set.
    for (previous, next) in keys.iter().zip(keys.iter().skip(1)) {
        ensure!(
            !next.starts_with(previous),
            "overlapping workspace paths {previous} and {next}"
        );
    }
    Ok(())
}

fn validate_schema(plan: &Plan) -> Result<()> {
    ensure!(plan.version == 1, "unsupported project version");
    ensure!(!plan.jobs.is_empty(), "empty pipeline");
    ensure!(
        plan.parameters.keys().all(|k| identifier(k)),
        "invalid parameter name"
    );
    if let Some(e) = &plan.engine {
        ensure!(
            identifier(&e.job)
                && e.pipeline.len() == 64
                && e.pipeline.bytes().all(|b| b.is_ascii_hexdigit()),
            "engine requires producer config hash and job"
        );
    }
    let mounts = || {
        plan.sources
            .iter()
            .map(|src| src.path.as_str())
            .chain(plan.engine.iter().map(|e| e.path.as_str()))
    };
    disjoint(mounts())?;
    if plan.sources.iter().any(|src| src.provider.is_some()) {
        ensure!(
            plan.sources
                .iter()
                .all(|src| src.shelf.is_none() && src.pr.is_none()),
            "snapshot sources cannot accompany untrusted reviews"
        );
    }
    for src in &plan.sources {
        ensure!(
            src.kind == "extension"
                || (src.extension.is_none()
                    && src.pin.is_none()
                    && src.tree_sha256.is_empty()
                    && src.provider.is_none()),
            "unexpected extension fields on built-in source"
        );
        ensure!(
            plan.isolated || (src.pr.is_none() && src.shelf.is_none()),
            "reviews require isolation"
        );
        ensure!(
            !plan.isolated || (!src.lfs && !src.submodules),
            "isolated jobs cannot use LFS or submodules"
        );
        match src.kind.as_str() {
            "git" => git::validate(src).context(Problem("git_configuration", "sources.git"))?,
            "lode" => lode::validate(src).context(Problem("lode_configuration", "sources.lode"))?,
            "extension" => extensions::validate_source(src)
                .context(Problem("extension_configuration", "sources.extension"))?,
            _ => bail!("unknown source type"),
        }
    }

    let mut outgoing: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut pending = BTreeMap::new();
    let mut ready = Vec::new();
    for (id, job) in &plan.jobs {
        smelter_protocol::validate_accelerator_job(plan, job)
            .context(Problem("accelerator_policy", "jobs.accelerator"))?;
        if plan.isolated && job.publish {
            return Err(anyhow::anyhow!("isolated jobs cannot publish"))
                .context(Problem("publish_policy", "jobs.publish"));
        }
        if let Some(e) = &plan.engine {
            disjoint(
                std::iter::once(e.path.as_str()).chain(job.artifacts.iter().map(String::as_str)),
            )?;
        }
        ensure!(identifier(id), "invalid job identifier {id}");
        if let Some(step) = &job.step {
            extensions::validate_step(job, step)
                .context(Problem("extension_configuration", "jobs.step"))?;
            disjoint(
                mounts()
                    .chain(job.inputs.iter().map(|i| i.path.as_str()))
                    .chain(job.artifacts.iter().map(String::as_str)),
            )?;
        } else {
            ensure!(
                job.command.first().is_some_and(|s| !s.trim().is_empty())
                    && !job.command.iter().any(|s| s.contains('\0')),
                "invalid command in {id}"
            );
        }
        if let Some(report) = &job.report {
            ensure!(
                extensions::valid_id(&report.extension) && job.artifacts.contains(&report.artifact),
                "report requires an approved extension and a declared artifact"
            );
        }
        ensure!(
            job.timeout_secs > 0 && job.timeout_secs <= 31_536_000,
            "invalid timeout in {id}"
        );
        if job.publish && job.safe_retry {
            return Err(anyhow::anyhow!(
                "publishing job {id} cannot automatically retry"
            ))
            .context(Problem("publish_policy", "jobs.publish"));
        }
        ensure!(
            job.requires.labels.iter().all(|l| !l.trim().is_empty())
                && job
                    .requires
                    .tools
                    .iter()
                    .all(|(k, v)| !k.trim().is_empty() && !v.trim().is_empty()),
            "invalid requirements in {id}"
        );
        disjoint(job.artifacts.iter().map(String::as_str))?;
        disjoint(mounts().chain(job.inputs.iter().map(|i| i.path.as_str())))?;
        let mut edges = BTreeSet::new();
        for dependency in &job.needs {
            if !plan.jobs.contains_key(dependency) {
                return Err(anyhow::anyhow!("{id} needs unknown job {dependency}"))
                    .context(Problem("missing_dependency", "jobs.needs"));
            }
            ensure!(
                edges.insert(dependency),
                "duplicate dependency {dependency}"
            );
            outgoing.entry(dependency).or_default().push(id);
        }
        for input in &job.inputs {
            ensure!(
                edges.contains(&input.from)
                    && plan.jobs[&input.from].artifacts.contains(&input.path),
                "{id} requires a declared artifact of a direct dependency"
            );
        }
        pending.insert(id.as_str(), edges.len());
        if edges.is_empty() {
            ready.push(id.as_str());
        }
    }
    let mut count = 0;
    while let Some(id) = ready.pop() {
        count += 1;
        for child in outgoing.remove(id).unwrap_or_default() {
            let degree = pending.get_mut(child).context("unknown job")?;
            *degree -= 1;
            if *degree == 0 {
                ready.push(child);
            }
        }
    }
    if count != plan.jobs.len() {
        return Err(anyhow::anyhow!("dependency cycle"))
            .context(Problem("dependency_cycle", "jobs.needs"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Plan> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("smelter.yml");
        fs::write(&path, text)?;
        load(&path, None, &[])
    }

    #[test]
    fn legacy_snapshot_roundtrip_and_hash_are_unchanged() -> Result<()> {
        let saved = r#"{"version":1,"config_hash":"2d526b973a45fa20f11a2a3cd260b071f1b60f65a32c378c786da15f26bd95be","sources":[],"parameters":{},"jobs":{"demo":{"command":["tool"],"needs":[],"artifacts":[],"inputs":[],"requires":{"labels":[],"os":null,"tools":{},"memory_mb":0,"disk_mb":0,"gpu":false},"timeout_secs":3600,"safe_retry":false,"publish":false}}}"#;
        let plan: Plan = serde_json::from_str(saved)?;
        validate(&plan)?;
        assert_eq!(serde_json::to_string(&plan)?, saved);
        assert_eq!(parse("version: 1\njobs: {demo: {command: [tool]}}")?, plan);
        Ok(())
    }

    #[test]
    fn only_a_registered_project_can_request_pinned_modules() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("step.yml");
        let valid = "version: 1\njobs:\n  build: {command: [tool], artifacts: [input]}\n  run:\n    needs: [build]\n    inputs: [{from: build, path: input}]\n    artifacts: [result]\n    step: {extension: example.step, recipe: uppercase}\n";
        fs::write(&file, valid)?;
        assert!(preview(&file)?.has_extensions());
        assert!(load(&file, None, &[]).is_err());
        for field in [
            "publish: true",
            "safe_retry: true",
            "command: []",
            "report: {extension: example.report, artifact: missing}",
        ] {
            fs::write(&file, format!("{valid}    {field}\n"))?;
            assert!(preview(&file).is_err(), "{field}");
        }
        for replacement in [
            "recipe: ../forbidden",
            "recipe: uppercase, path: bad",
            "recipe: uppercase, permissions: [receiver.write]",
            "recipe: uppercase, pin: {kind: step, id: example.step, version: 1.0.0, sha256: forged}",
        ] {
            fs::write(&file, valid.replace("recipe: uppercase", replacement))?;
            assert!(preview(&file).is_err(), "{replacement}");
        }
        Ok(())
    }

    #[test]
    fn event_binding_is_exact_and_cannot_downgrade_isolation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("pipeline.yml");
        let url = "https://example.org/game";
        let config = format!(
            "version: 1\nsources: [{{kind: lode, path: data, url: {url}}}]\njobs: {{test: {{command: [test]}}}}"
        );
        fs::write(&file, &config)?;
        let run = |endpoint: &str| {
            triggered(
                &file,
                None,
                &[],
                Pin::Lode {
                    path: "data".into(),
                    url: endpoint.into(),
                    revision: 123,
                    shelf: Some(Shelf { id: 17, version: 2 }),
                },
            )
        };
        assert!(run("https://example.org/other").is_err());
        let mut plan = run(url)?;
        assert!(plan.isolated);
        assert_eq!(plan.sources[0].revision, "123");
        plan.isolated = false;
        plan.config_hash = hash(&plan)?;
        assert!(validate(&plan).is_err());
        fs::write(&file, config.replace("command:", "publish: true, command:"))?;
        assert!(run(url).is_err());
        Ok(())
    }

    #[test]
    fn same_normalized_plan_from_both_forms() -> Result<()> {
        let direct = parse(
            "version: 1\nparameters: {mode: 'Debug & Test'}\njobs:\n  compile:\n    command: [tool, 'build=${mode}']\n    timeout_secs: 15",
        )?;
        let dir = tempfile::tempdir()?;
        let root = dir.path().join(".smelter");
        fs::create_dir_all(root.join("templates"))?;
        fs::create_dir(root.join("pipelines"))?;
        let file = root.join("project.yml");
        fs::write(&file, "version: 1\nparameters: {mode: Release}")?;
        fs::write(
            root.join("templates/base.yml"),
            "command: [tool, 'build=${mode}']\ntimeout_secs: 1",
        )?;
        fs::write(
            root.join("pipelines/ci.yml"),
            "jobs: {compile: {template: base, timeout_secs: 15}}",
        )?;
        let mut compiled = load(&file, Some("ci"), &["mode=Debug & Test".into()])?;
        assert_eq!(direct, compiled);
        assert_eq!(
            compiled.jobs["compile"].command,
            ["tool", "build=Debug & Test"]
        );
        assert!(load(&file, Some("../templates/base"), &[]).is_err());
        assert!(load(&file, Some("ci"), &["undeclared=value".into()]).is_err());
        compiled.parameters.clear();
        assert!(validate(&compiled).is_err());
        Ok(())
    }

    #[test]
    fn graph_and_schema_errors_fail_before_resolution() {
        for jobs in [
            "x: {command: [a], needs: [y]}, y: {command: [b], needs: [x]}",
            "x: {command: [a], needs: [missing]}",
            "x: {command: [a], needs: [x]}",
            "x: {command: [a], inputs: [{from: missing, path: file}]}",
            "x: {command: [a], artifacts: ['../out']}",
            "x: {command: [a], safe_retry: true, publish: true}",
            "x: {command: [a], undeclared: hello}",
            "x: {command: [a], command: [b]}",
            "x: {command: ['${undeclared}']}",
            "x: {command: []}",
        ] {
            assert!(
                parse(&format!("version: 1\njobs: {{{jobs}}}")).is_err(),
                "{jobs}"
            );
        }
        assert!(parse("version: 2\njobs: {x: {command: [a]}}").is_err());
        let graph = "version: 1\njobs: {x: {command: [a], artifacts: [out]}, y: {command: [b], needs: [x], inputs: [{from: x, path: out}]}}";
        assert!(parse(graph).is_ok());
        assert!(parse(&graph.replace("path: out", "path: wrong")).is_err());
    }

    #[test]
    fn mounts_and_artifacts_are_portable_and_disjoint() {
        for bad in [
            "",
            "/",
            "./src",
            "dir//src",
            "dir/..",
            "dir/../src",
            "C:/src",
            r"..\src",
            "foo:bar",
            "path/aux.txt",
            "nul",
            "folder.",
        ] {
            assert!(relative(bad).is_err(), "{bad}");
        }
        assert!(disjoint(["assets", "ASSETS/ui"]).is_err());
        assert!(disjoint(["assets", "assets"]).is_err());
        assert!(disjoint(["assets", "assets2/ui", "src"]).is_ok());
    }
}
