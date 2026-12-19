//! External local receiver. Only the publisher can authorize a write or open a file.
//! The child sees protocol metadata and can never supply a path or a server command.
use super::adapters::{Action, Adapter, verify_file};
use super::{Api, Approval, Delivery, Failure, active, check, response};
use anyhow::{Context, Result, ensure};
use futures_util::future::LocalBoxFuture;
use serde_json::{Value, json};
use smelter_protocol::extensions::{self as ext, Identity};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

const TIMEOUT: Duration = Duration::from_secs(10);

pub(super) struct Receiver {
    pub dir: PathBuf,
    pub path: PathBuf,
    pub identity: Identity,
}

fn exists(file: &Path) -> Result<bool> {
    match file.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn persist(path: &Path, value: &Value) -> Result<()> {
    let parent = path.parent().context("missing journal")?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(&serde_json::to_vec(value)?)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

fn matches_record(path: &Path, value: &Value) -> Result<()> {
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= 8192 && fs::read(path)? == serde_json::to_vec(value)?,
        "receipt mismatch"
    );
    Ok(())
}

impl Adapter for Receiver {
    fn exportable(&self) -> Result<()> {
        self.current()?;
        for action in ["preview", "prepare", "publish", "verify", "reconcile"] {
            ext::check(&self.dir, &self.identity, action)?;
        }
        Ok(())
    }
    fn check(&self, probe: bool) -> Result<Option<&'static str>, &'static str> {
        self.exportable().map_err(|_| "extension_unavailable")?;
        if probe {
            check::probe_folder(&self.path).map_err(|_| "folder_probe_failed")?;
        }
        Ok(None)
    }
    fn invoke<'a>(
        &'a self,
        api: &'a Api,
        grant: &'a Approval<'_>,
        action: Action<'a>,
    ) -> LocalBoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            self.run(api, grant, action).await.map_err(|error| {
                // No child output, raw OS errors, paths or private profile data in the CLI.
                let code = error.downcast_ref::<Failure>().map_or_else(
                    || match action {
                        Action::Verify { .. } => "external verification failed",
                        Action::Reconcile { .. } => "external reconciliation failed",
                        Action::Publish
                            if grant.uncertain.load(std::sync::atomic::Ordering::Relaxed) =>
                        {
                            "transport_unknown"
                        }
                        _ => "preparation_failed",
                    },
                    |failure| failure.0,
                );
                Failure(code).into()
            })
        })
    }
}

impl Receiver {
    fn check_profile(&self, target: &super::Target) -> Result<()> {
        ensure!(
            self.path.canonicalize()? == self.path && self.path.symlink_metadata()?.is_dir(),
            "receiver changed"
        );
        ensure!(
            super::routes(&self.dir, false)?
                .iter()
                .any(|r| r.target == *target),
            "profile changed"
        );
        self.current()
    }

    // Only the local receiver assigns a BuildID. Publish the binding and the
    // immutable bytes together, so a crash cannot separate them.
    fn submit_build(
        &self,
        file: &Path,
        destination: &Path,
        d: &Delivery,
        record: &Value,
    ) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        let stage = tempfile::Builder::new()
            .prefix(".build-")
            .tempdir_in(&self.path)?;
        self.accept(file, &stage.path().join(&id), d)?;
        persist(
            &stage.path().join("receipt.json"),
            &json!({"request":record,"receipt":{"remote_id":id,"sha256":d.sha256}}),
        )?;
        ensure!(!exists(destination)?, "already accepted");
        fs::rename(stage.path(), destination)?;
        #[cfg(unix)]
        fs::File::open(&self.path)?.sync_all()?;
        Ok(id)
    }

    fn current(&self) -> Result<()> {
        ensure!(
            ext::active(&self.dir, &self.identity.id, "delivery")? == self.identity,
            "inactive implementation"
        );
        Ok(())
    }

    fn accept(&self, file: &Path, destination: &Path, d: &Delivery) -> Result<()> {
        ensure!(self.path.canonicalize()? == self.path, "receiver changed");
        let stage = tempfile::Builder::new()
            .prefix(".smelter-")
            .tempdir_in(&self.path)?;
        let copy = stage.path().join("package");
        let mut out = fs::File::create_new(&copy)?;
        ensure!(
            io::copy(
                &mut std::io::Read::take(fs::File::open(file)?, d.size + 1),
                &mut out
            )? == d.size,
            "wrong package size"
        );
        out.sync_all()?;
        drop(out);
        verify_file(&copy, &d.sha256)?;
        fs::hard_link(&copy, destination)?;
        #[cfg(unix)]
        fs::File::open(&self.path)?.sync_all()?;
        verify_file(destination, &d.sha256)?;
        Ok(())
    }

    async fn assignment(
        &self,
        api: &Api,
        grant: &Approval<'_>,
        action: Action<'_>,
    ) -> Result<Delivery> {
        let target = &grant.state.target;
        let d: Delivery = if matches!(action, Action::Publish | Action::Preview) {
            self.current()?;
            let d = active(api, &target.project)
                .await?
                .context("no QA assignment")?;
            ensure!(
                Some(&d.sha256) == grant.snapshot.sha256.as_ref(),
                "wrong QA package"
            );
            d
        } else {
            let d: Delivery = response(api.get(&format!("channels/{}", grant.id()))).await?;
            ensure!(
                grant.state.run_id.as_ref() == Some(&d.run_id)
                    && grant.state.attempt_id.as_ref() == Some(&d.attempt_id),
                "wrong delivery attempt"
            );
            d
        };
        ensure!(
            d.id == grant.id()
                && d.project == target.project
                && d.channel == "qa"
                && matches!(d.actor.as_str(), "admin" | "publisher")
                && d.action == "assign"
                && (1..=9_007_199_254_740_991).contains(&d.size)
                && d.sha256.len() == 64
                && d.sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "invalid delivery"
        );
        for id in [&d.id, &d.run_id, &d.attempt_id] {
            ensure!(Uuid::parse_str(id)?.to_string() == *id, "invalid UUID");
        }
        Ok(d)
    }

    async fn run(&self, api: &Api, grant: &Approval<'_>, action: Action<'_>) -> Result<Value> {
        let target = &grant.state.target;
        let ext = target.extension.as_ref().context("missing delivery pin")?;
        let pin = &ext.identity;
        let fresh = matches!(action, Action::Publish | Action::Preview);
        let d = self.assignment(api, grant, action).await?;
        ensure!(
            !ext.build_receiver || d.size <= 256 * 1024 * 1024,
            "oversized build"
        );
        ensure!(self.path.canonicalize()? == self.path, "receiver changed");
        if fresh {
            self.check_profile(target)?;
        }
        let mut input = json!({
            "artifact":{"run_id":d.run_id,"attempt_id":d.attempt_id,"sha256":d.sha256,"bytes":d.size},
            "assignment":d.id,"target":target.id,"profile":target.fingerprint,"scope":ext.scope,
        });

        // Staging stays private until start_effect. No bytes in the receiver at preview or prepare.
        let temp = tempfile::tempdir_in(&self.dir)?;
        let file = temp.path().join("package");
        if fresh || matches!(action, Action::Verify { .. }) {
            d.fetch(api, &file)
                .await
                .context(Failure("package_unavailable"))?;
        }
        if matches!(action, Action::Preview) {
            let response =
                ext::invoke(&self.dir, pin, "preview", input, json!({}), TIMEOUT).await?;
            ensure!(response == json!({"acceptable":true}), "preview rejected");
            return Ok(json!({"acceptable":true,"sha256":d.sha256,"size":d.size}));
        }

        let op = grant
            .state
            .operation
            .as_deref()
            .context("missing operation")?;
        ensure!(Uuid::parse_str(op)?.to_string() == op, "invalid operation");
        input["operation"] = json!(op);
        let journal = self.dir.join("delivery-journal");
        let intent = journal.join(format!("{op}.intent"));
        let receipt = journal.join(format!("{op}.receipt"));
        let record = json!({"project":target.project,"extension":ext,"request":input});
        let proof = json!({"remote_id":op,"sha256":d.sha256});
        let destination = self.path.join(op);

        if matches!(action, Action::Publish) {
            let mut prepare = input.clone();
            prepare["intent"] = json!("publish");
            ensure!(
                ext::invoke(&self.dir, pin, "prepare", prepare, json!({}), TIMEOUT).await?
                    == json!({"prepared":true}),
                "prepare rejected"
            );
            fs::create_dir_all(&journal)?;
            ensure!(journal.symlink_metadata()?.is_dir(), "invalid journal");
            #[cfg(unix)]
            fs::File::open(&self.dir)?.sync_all()?;
            if exists(&destination)? || exists(&intent)? || exists(&receipt)? {
                grant.mark_uncertain();
                return Err(Failure("folder_conflict").into());
            }
            let _lease = ext::lock_registry(&self.dir)?;
            let session = ext::Session::open(&self.dir, pin, "publish").await?;
            self.check_profile(target)?;
            if grant.start_effect(api).await.is_err() {
                // A lost response can mean the server already committed sending.
                // Never execute with an unconfirmed grant, even if a reread says sending.
                grant.mark_uncertain();
                let _ = super::load(api, &target.project).await;
                return Err(Failure("transport_unknown").into());
            }
            self.check_profile(target)?;
            persist(&intent, &record)?;
            ensure!(
                session.execute(input, json!({}), TIMEOUT).await? == proof,
                "invalid delivery receipt"
            );
            self.check_profile(target)?;
            let id = if ext.build_receiver {
                self.submit_build(&file, &destination, &d, &record)?
            } else {
                self.accept(&file, &destination, &d)?;
                op.to_owned()
            };
            let accepted = json!({"request":record,"receipt":{"remote_id":id,"sha256":d.sha256}});
            persist(&receipt, &accepted).context(Failure("receipt_unknown"))?;
            return Ok(json!({"status":"uploaded","remote_id":id}));
        }

        if let Action::Reconcile { absent: true, .. } = action {
            ensure!(
                !exists(&destination)? && !exists(&receipt)?,
                "delivery exists"
            );
            if exists(&intent)? {
                matches_record(&intent, &record)?;
            }
            let out = ext::invoke(
                &self.dir,
                pin,
                "reconcile",
                input,
                json!({"remote_id":null,"sha256":null}),
                TIMEOUT,
            )
            .await?;
            ensure!(
                out == json!({"state":"absent"}) && !exists(&destination)? && !exists(&receipt)?,
                "presence uncertain"
            );
            return Ok(json!({"status":"failed"}));
        }
        matches_record(&intent, &record)?;
        let id = if ext.build_receiver {
            ensure!(
                destination.symlink_metadata()?.is_dir(),
                "invalid destination"
            );
            let path = destination.join("receipt.json");
            let meta = path.symlink_metadata()?;
            ensure!(meta.is_file() && meta.len() <= 8192, "invalid receipt");
            let value: Value = serde_json::from_slice(&fs::read(&path)?)?;
            let id = value["receipt"]["remote_id"]
                .as_str()
                .context("missing build id")?;
            ensure!(ext.accepts_receipt(id, Some(op)), "invalid build id");
            matches_record(
                &path,
                &json!({"request":record,"receipt":{"remote_id":id,"sha256":d.sha256}}),
            )?;
            id.to_owned()
        } else {
            op.to_owned()
        };
        let proof = json!({"remote_id":id,"sha256":d.sha256});
        let accepted = json!({"request":record,"receipt":proof});
        let mut relative = PathBuf::from(op);
        if ext.build_receiver {
            relative.push(&id);
        }
        let destination = self.path.join(&relative);
        ensure!(
            destination.symlink_metadata()?.len() == d.size,
            "wrong size"
        );
        verify_file(&destination, &d.sha256)?;
        match action {
            Action::Verify { directory, remote } => {
                ensure!(remote == id, "wrong remote");
                matches_record(&receipt, &accepted)?;
                input["remote_id"] = json!(id);
                let out = ext::invoke(&self.dir, pin, "verify", input, proof, TIMEOUT).await?;
                ensure!(
                    out == json!({"verified":true,"remote_id":id,"sha256":d.sha256}),
                    "verify failed"
                );
                verify_file(&destination, &d.sha256)?;
                verify_file(&directory.join(relative), &d.sha256)?;
                Ok(json!({"status":"verified","remote_id":id}))
            }
            Action::Reconcile { remote, .. } => {
                ensure!(remote == Some(id.as_str()), "wrong remote");
                let out = ext::invoke(&self.dir, pin, "reconcile", input, proof, TIMEOUT).await?;
                ensure!(
                    out == json!({"state":"accepted","remote_id":id,"sha256":d.sha256}),
                    "reconcile failed"
                );
                verify_file(&destination, &d.sha256)?;
                if exists(&receipt)? {
                    matches_record(&receipt, &accepted)?;
                } else {
                    persist(&receipt, &accepted)?;
                }
                Ok(json!({"status":"reconciled","remote_id":id}))
            }
            _ => unreachable!(),
        }
    }
}
