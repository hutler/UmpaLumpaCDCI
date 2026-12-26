//! Transfer only declared files. Build commands never receive credentials.
use anyhow::{Context, Result, ensure};
use reqwest::{Body, Client};
use sha2::{Digest, Sha256};
use smelter_protocol::Assignment;
use std::path::{Path, PathBuf};
use tokio::{
    fs::{self, File},
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
};
use tokio_util::io::ReaderStream;

const HASH: &str = "x-smelter-sha256";

/// Resolve each directory before descending into it. Reject parent links,
/// Windows alternate streams and paths outside this attempt's workspace.
pub(super) async fn local_path(root: &Path, path: &str, create: bool) -> Result<PathBuf> {
    let mut result = root.to_owned();
    let mut parts = path.split('/').peekable();
    while let Some(component) = parts.next() {
        ensure!(
            !component.is_empty()
                && !component.contains(['\\', ':', '\0'])
                && !component.ends_with(['.', ' ']),
            "invalid artifact path"
        );
        result.push(component);
        if parts.peek().is_none() {
            break;
        }
        if create && !result.try_exists()? {
            fs::create_dir(&result).await?;
        }
        ensure!(
            fs::symlink_metadata(&result).await?.is_dir(),
            "invalid artifact directory"
        );
    }
    let root = fs::canonicalize(root).await?;
    if create {
        let parent = result.parent().context("missing parent")?;
        ensure!(
            fs::canonicalize(parent).await?.starts_with(&root),
            "artifact destination escapes workspace"
        );
    } else {
        ensure!(
            fs::symlink_metadata(&result).await?.is_file()
                && fs::canonicalize(&result).await?.starts_with(&root),
            "artifact must be a regular file in this workspace"
        );
    }
    Ok(result)
}

pub async fn download(
    client: &Client,
    server: &str,
    bearer: &str,
    attempt_id: &str,
    job: &Assignment,
    cwd: &Path,
) -> Result<()> {
    for input in &job.inputs {
        let dest = local_path(cwd, &input.path, true).await?;
        let mut response = client
            .get(format!("{server}/api/v1/runs/{}/artifact", input.run_id))
            .query(&[("path", input.path.as_str()), ("attempt_id", attempt_id)])
            .bearer_auth(bearer)
            .send()
            .await?
            .error_for_status()?;
        let hash = response
            .headers()
            .get(HASH)
            .context("missing artifact digest")?
            .to_str()?
            .to_owned();
        ensure!(
            input.sha256.is_empty() || input.sha256 == hash,
            "artifact digest differs from the frozen plan"
        );
        let size = response.content_length().context("missing artifact size")?;
        if job.step.is_some() {
            ensure!(
                !input.attempt_id.is_empty()
                    && !input.sha256.is_empty()
                    && size <= crate::extension::TEXT_LIMIT as u64,
                "missing or oversized step input"
            );
        }
        let mut out = File::create_new(&dest)
            .await
            .context("artifact input already exists or could not be created")?;
        let mut digest = Sha256::new();
        let mut count = 0;
        while let Some(chunk) = response.chunk().await? {
            digest.update(&chunk);
            count += chunk.len() as u64;
            out.write_all(&chunk).await?;
        }
        out.flush().await?;
        ensure!(
            count == size && format!("{:x}", digest.finalize()) == hash,
            "artifact input verification failed"
        );
    }
    Ok(())
}

/// Ordinary jobs require the entire set. Open each declared path before the
/// first PUT, but recheck it in upload too: preflight is not a filesystem lock.
pub async fn preflight(job: &Assignment, cwd: &Path) -> Result<()> {
    for path in &job.artifacts {
        async {
            let src = local_path(cwd, path, false).await?;
            File::open(src).await?;
            Ok::<_, anyhow::Error>(())
        }
        .await
        .with_context(|| format!("missing or invalid artifact: {path}"))?;
    }
    Ok(())
}

pub async fn upload(
    client: &Client,
    server: &str,
    bearer: &str,
    attempt_id: &str,
    job: &Assignment,
    cwd: &Path,
    success: bool,
) -> Result<()> {
    let game = job.artifacts.iter().any(|p| p == "game.jsonl");
    for path in &job.artifacts {
        // A crash can happen before the first frame. Preserve the remaining
        // evidence, while still rejecting links and invalid paths. The server
        // decides whether a successful test requires a screenshot.
        let src = match local_path(cwd, path, false).await {
            Err(err)
                if game
                    && (!success || matches!(path.as_str(), "screen.png" | "crash.dmp"))
                    && err
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                continue;
            }
            result => result,
        }
        .with_context(|| format!("missing or invalid artifact: {path}"))?;
        let mut file = File::open(src).await?;
        let mut digest = Sha256::new();
        let mut buffer = vec![0; 64 * 1024];
        let mut size = 0u64;
        loop {
            let count = file.read(&mut buffer).await?;
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count]);
            size += count as u64;
        }
        file.rewind().await?;
        client
            .put(format!("{server}/api/v1/attempts/{attempt_id}/artifact"))
            .query(&[("path", path)])
            .bearer_auth(bearer)
            .header(HASH, format!("{:x}", digest.finalize()))
            .header(reqwest::header::CONTENT_LENGTH, size)
            .body(Body::wrap_stream(ReaderStream::new(file)))
            .send()
            .await?
            .error_for_status()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn allow_nested_files_but_do_not_escape_workspace() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        for path in [
            "..",
            "../a",
            "x/../../a",
            "a\\b",
            "/a",
            "data:stream",
            "./a",
        ] {
            assert!(local_path(root, path, true).await.is_err());
        }
        let path = local_path(root, "build/ok.txt", true).await?;
        fs::write(&path, "OK").await?;
        assert_eq!(local_path(root, "build/ok.txt", false).await?, path);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.parent().unwrap(), root.join("link"))?;
            assert!(local_path(root, "link/bad", true).await.is_err());
        }
        Ok(())
    }
}
