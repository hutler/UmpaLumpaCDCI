//! A step gets the contents of one verified artifact. No job directories,
//! credentials, or command lines cross the module boundary.
use crate::artifacts::local_path;
use anyhow::{Context, Result, ensure};
use serde_json::json;
use sha2::{Digest, Sha256};
use smelter_protocol::{Assignment, Source, extensions, local};
use std::{path::Path, time::Duration};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};

pub(super) const TEXT_LIMIT: usize = 16 * 1024;

pub async fn sync(
    data: &Path,
    cwd: &Path,
    source: &Source,
    run: &str,
    attempt: &str,
) -> Result<()> {
    ensure!(
        !source
            .path
            .split('/')
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case(".smelter-sync")),
        "reserved source destination"
    );
    let stage = local::stage(data, source, run, attempt).await?;
    let dest = local_path(cwd, &source.path, true).await?;
    ensure!(
        std::fs::symlink_metadata(&dest).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        "source destination exists"
    );
    // Both directories are on the agent volume. Publish only a complete tree.
    std::fs::rename(stage.path(), dest)?;
    let _ = stage.keep();
    Ok(())
}

pub async fn run(
    data: &Path,
    cwd: &Path,
    job: &Assignment,
    run: &str,
    attempt: &str,
    log: &mpsc::Sender<String>,
) -> Result<i32> {
    let step = job.step.as_ref().context("missing step")?;
    let pin = step.pin.as_ref().context("missing step pin")?;
    ensure!(
        pin.kind == "step" && pin.id == step.extension && local::name(&step.recipe),
        "unexpected step binding"
    );
    let [artifact] = job.inputs.as_slice() else {
        anyhow::bail!("expected one step input")
    };
    let path = local_path(cwd, &artifact.path, false).await?;
    let mut bytes = Vec::new();
    File::open(path)
        .await?
        .take((TEXT_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .await?;
    ensure!(
        bytes.len() <= TEXT_LIMIT
            && !artifact.attempt_id.is_empty()
            && format!("{:x}", Sha256::digest(&bytes)) == artifact.sha256,
        "invalid or oversized step input"
    );
    let text = std::str::from_utf8(&bytes).context("step requires UTF-8 input")?;
    let input = json!({"run_id":run, "attempt_id":attempt, "recipe":step.recipe,
        "input":{"run_id":artifact.run_id, "attempt_id":artifact.attempt_id, "sha256":artifact.sha256, "bytes":bytes.len()}});
    let timeout = Duration::from_secs(job.timeout_secs.min(3600));
    log.send("Extension step started\n".into()).await?;
    let task = extensions::invoke_step(data, pin, "run", input, json!({"text":text}), timeout);
    tokio::pin!(task);
    let (result, mut files) = loop {
        tokio::select! {
            result = &mut task => break result.map_err(|_|anyhow::anyhow!("step extension failed or timed out"))?,
            _ = tokio::time::sleep(Duration::from_secs(5)) => log.send("Extension step running\n".into()).await?,
        }
    };
    let code = i32::try_from(
        result["exit_code"]
            .as_i64()
            .context("missing step exit code")?,
    )?;
    if code == 0 {
        let outputs = result["outputs"]
            .as_array()
            .context("missing step outputs")?;
        ensure!(
            files.len() == job.artifacts.len() && outputs.len() == files.len(),
            "wrong output count"
        );
        let mut verified = Vec::new();
        for item in outputs {
            let name = item["name"].as_str().context("missing output name")?;
            ensure!(
                local::name(name) && job.artifacts.iter().any(|s| s == name),
                "undeclared step output"
            );
            let content = files.remove(name).context("missing or duplicate output")?;
            ensure!(
                content.len() <= TEXT_LIMIT
                    && item["bytes"] == content.len()
                    && item["sha256"] == format!("{:x}", Sha256::digest(content.as_bytes())),
                "step output verification failed"
            );
            verified.push((name, content));
        }
        for (name, content) in verified {
            let mut out = File::create_new(cwd.join(name)).await?;
            out.write_all(content.as_bytes()).await?;
            out.flush().await?;
        }
    }
    log.send(format!("Extension step finished with exit code {code}\n"))
        .await?;
    Ok(code)
}
