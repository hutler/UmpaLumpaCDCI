use super::{Api, Pipeline, Run, display_pipeline, display_run, response};
use anyhow::{Result, bail, ensure};
use std::io::{self, Write};
use uuid::Uuid;

#[derive(clap::Args)]
pub(super) struct Page {
    /// Return a single page of 1..1000 records.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=1000))]
    limit: Option<u32>,
    /// Exclusive cursor: the last run, pipeline or assignment UUID on the previous page.
    #[arg(long)]
    before: Option<Uuid>,
    /// Export the entire matching history (also the compatibility default).
    #[arg(long, conflicts_with_all = ["limit","before"])]
    all: bool,
}

impl Page {
    pub(super) async fn show(
        self,
        api: &Api,
        path: &str,
        project: Option<String>,
        json: bool,
    ) -> Result<()> {
        let mut cursor = self.before.map(|id| id.to_string());
        let limit = self.limit.or(self.before.map(|_| 50));
        let request = |cursor: &Option<String>, size: Option<u32>| {
            api.get(path)
                .query(&[("project", &project), ("before", cursor)])
                .query(&[("limit", size)])
        };
        // Preserve the original JSON array and the server's single WAL snapshot.
        // Never buffer an unbounded Vec or construct a second string copy.
        if json || path == "channels" {
            let mut reply = request(&cursor, limit).send().await?;
            if !reply.status().is_success() {
                bail!("HTTP {}: {}", reply.status(), reply.text().await?);
            }
            let mut out = io::stdout().lock();
            while let Some(bytes) = reply.chunk().await? {
                out.write_all(&bytes)?;
            }
            writeln!(out)?;
            return Ok(());
        }
        let size = limit.unwrap_or(100);
        loop {
            let request = request(&cursor, Some(size));
            let (len, next) = match path {
                "runs" => {
                    let page: Vec<Run> = response(request).await?;
                    for run in &page {
                        display_run(run);
                    }
                    (page.len(), page.last().map(|r| r.run_id.clone()))
                }
                "pipelines" => {
                    let page: Vec<Pipeline> = response(request).await?;
                    let next = page.last().map(|p| p.pipeline_id.clone());
                    let len = page.len();
                    for p in page {
                        display_pipeline(&p, false)?;
                    }
                    (len, next)
                }
                _ => unreachable!("only run and pipeline history have text views"),
            };
            if limit.is_some() || len != size as usize {
                break;
            }
            ensure!(
                next.is_some() && next != cursor,
                "server did not advance history cursor"
            );
            cursor = next;
        }
        Ok(())
    }
}
