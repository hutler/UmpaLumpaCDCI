use super::*;
use serde_json::Value;
use smelter_protocol::{PullRequest, Shelf};

fn sha(value: &Value) -> Result<String> {
    let value = value.as_str().context("missing SHA")?;
    ensure!(
        value.len() == 40
            && value.bytes().all(|b| b.is_ascii_hexdigit())
            && value.bytes().any(|b| b != b'0'),
        "invalid commit or tree SHA"
    );
    Ok(value.to_ascii_lowercase())
}

fn number(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .filter(|n| *n > 0)
        .context("expected a positive identifier")
}

fn pr(value: &Value) -> Result<Target> {
    Ok(Target::Pr {
        number: number(&value["number"])?,
        base: sha(&value["base"]["sha"])?,
        head: sha(&value["head"]["sha"])?,
    })
}

fn shelf(id: &Value, detail: &Value) -> Result<Target> {
    Ok(Target::Shelf {
        id: number(id)?,
        version: number(&detail["version"])?,
        base: number(&detail["base_rev"])?,
    })
}

impl Trigger {
    pub(super) fn source_url(&self) -> String {
        if self.github() {
            format!("https://github.com/{}.git", self.repository)
        } else {
            format!("{}/{}", self.api, self.repository)
        }
    }

    pub(super) fn parse_event(&self, event: &Value) -> Result<Option<Target>> {
        ensure!(event.is_object(), "expected webhook object");
        if self.github() {
            if event["zen"].is_string() && event["hook_id"].is_number() {
                return Ok(None);
            }
            ensure!(
                event["repository"]["full_name"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&self.repository)),
                "wrong repository"
            );
            let change = &event["pull_request"];
            return match self.kind {
                Kind::GithubPush
                    if event["ref"] == format!("refs/heads/{}", self.branch)
                        && event["deleted"] != true =>
                {
                    Ok(Some(Target::Push {
                        head: sha(&event["after"])?,
                    }))
                }
                Kind::GithubPr
                    if change["base"]["ref"] == self.branch
                        && matches!(
                            event["action"].as_str(),
                            Some("opened" | "synchronize" | "reopened" | "ready_for_review")
                        ) =>
                {
                    Ok(Some(pr(change)?))
                }
                _ => Ok(None),
            };
        }
        let name = event["event"].as_str().context("missing event name")?;
        if name == "ping" {
            return Ok(None);
        }
        ensure!(event["depot"] == self.repository, "wrong depot");
        let data = &event["data"];
        if data["branch"] != self.branch {
            return Ok(None);
        }
        match (self.kind, name) {
            (Kind::LodeRevision, "revision.created" | "branch.created") => {
                Ok(Some(Target::Revision {
                    rev: number(&data["rev"])?,
                }))
            }
            (Kind::LodeShelf, "shelf.created" | "shelf.updated") => {
                Ok(Some(shelf(&data["shelf_id"], data)?))
            }
            _ => Ok(None),
        }
    }
}

impl Worker {
    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let c = &self.config;
        let prefix = if c.github() { "repos" } else { "api/v1/depots" };
        // Build every URL from operator configuration. Provider payloads may only
        // supply validated numeric identifiers or hexadecimal object names.
        let url = format!("{}/{}/{}/{}", c.api, prefix, c.repository, path);
        let mut request = self.client.get(url).query(query);
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await?;
        ensure!(
            response.status().is_success(),
            "provider returned {} for {path}",
            response.status()
        );
        Ok(response.json().await?)
    }

    pub(super) async fn resolve(
        &self,
        target: Target,
    ) -> Result<Option<(Pin, Option<checks::Target>)>> {
        let c = &self.config;
        let path = c.source.clone();
        let url = c.source_url();
        let result = match target {
            Target::Schedule { .. } => (Pin::Schedule, None),
            Target::Revision { rev } => {
                let value = self.get(&format!("revisions/{rev}"), &[]).await?;
                ensure!(
                    value["rev"] == rev && value["branch"] == c.branch,
                    "unexpected revision or branch"
                );
                (
                    Pin::Lode {
                        path,
                        url,
                        revision: rev,
                        shelf: None,
                    },
                    None,
                )
            }
            Target::Shelf { id, version, base } => {
                let detail = self.get(&format!("shelves/{id}"), &[]).await?;
                ensure!(
                    detail["id"] == id && detail["state"].is_string(),
                    "unexpected shelf"
                );
                if detail["state"] != "open" || number(&detail["version"])? > version {
                    return Ok(None);
                }
                ensure!(
                    detail["branch"] == c.branch
                        && detail["version"] == version
                        && detail["base_rev"] == base,
                    "shelf identity mismatch"
                );
                (
                    Pin::Lode {
                        path,
                        url,
                        revision: base,
                        shelf: Some(Shelf { id, version }),
                    },
                    Some(checks::Target::Lode {
                        depot: c.repository.clone(),
                        base,
                        shelf: id,
                        version,
                        name: c.check.clone().context("missing shelf check")?,
                    }),
                )
            }
            Target::Push { head } => (
                Pin::Git {
                    path,
                    url,
                    revision: head,
                    pr: None,
                },
                None,
            ),
            Target::Pr { number, base, head } => {
                // A stale delivery can only be skipped. Never substitute the live
                // revision for the requested one, including during crash recovery.
                let current = self.get(&format!("pulls/{number}"), &[]).await?;
                ensure!(
                    current["number"] == number && current["state"].is_string(),
                    "unexpected PR"
                );
                if current["state"] != "open"
                    || current["base"]["ref"] != c.branch
                    || sha(&current["head"]["sha"])? != head
                    || sha(&current["base"]["sha"])? != base
                {
                    return Ok(None);
                }
                let commit = self.get(&format!("commits/{head}"), &[]).await?;
                ensure!(sha(&commit["sha"])? == head, "unexpected GitHub commit");
                let tree = sha(&commit["commit"]["tree"]["sha"])?;
                let pull = PullRequest {
                    number,
                    base: base.clone(),
                    head: head.clone(),
                    tree: tree.clone(),
                };
                (
                    Pin::Git {
                        path,
                        url,
                        revision: head.clone(),
                        pr: Some(pull),
                    },
                    Some(checks::Target::GitHub {
                        repo: c.repository.clone(),
                        number,
                        base,
                        head,
                        tree,
                        name: c.check.clone().context("missing PR check")?,
                    }),
                )
            }
        };
        Ok(Some(result))
    }

    pub(super) async fn poll(&self, pool: &SqlitePool) -> Result<Option<i64>> {
        let c = &self.config;
        match c.kind {
            Kind::Schedule => {
                let seconds = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
                let slot = seconds / c.every_secs.context("missing period")?;
                enqueue(pool, &self.scope, &Target::Schedule { slot }, None).await?;
            }
            Kind::GithubPush => {
                // Reconcile the branch tip. Signed push deliveries preserve
                // intermediate tips even if the branch moves before dispatch.
                let body = self
                    .get("commits", &[("sha", &c.branch), ("per_page", "1")])
                    .await?;
                let head = sha(&body[0]["sha"])?;
                enqueue(pool, &self.scope, &Target::Push { head }, None).await?;
            }
            Kind::GithubPr => {
                for page in 1u64.. {
                    let body = self
                        .get(
                            "pulls",
                            &[
                                ("base", &c.branch),
                                ("state", "open"),
                                ("per_page", "100"),
                                ("page", &page.to_string()),
                            ],
                        )
                        .await?;
                    let list = body.as_array().context("expected PR list")?;
                    for item in list {
                        ensure!(item["base"]["ref"] == c.branch, "unexpected PR base branch");
                        enqueue(pool, &self.scope, &pr(item)?, None).await?;
                    }
                    if list.len() < 100 {
                        break;
                    }
                }
            }
            Kind::LodeRevision | Kind::LodeShelf => {
                let after: Option<i64> =
                    sqlx::query_scalar("SELECT after_id FROM event_cursors WHERE scope=?")
                        .bind(&self.scope)
                        .fetch_optional(pool)
                        .await?;
                let after = after.unwrap_or(c.after);
                let body = self.get("events", &[("after", &after.to_string())]).await?;
                let next = body["next"]
                    .as_i64()
                    .filter(|n| *n >= after)
                    .context("invalid Lode cursor")?;
                if body["truncated"]
                    .as_bool()
                    .context("missing Lode retention status")?
                {
                    self.recover(pool).await?;
                }
                for event in body["events"].as_array().context("expected event list")? {
                    if let Some(target) = c.parse_event(event)? {
                        enqueue(pool, &self.scope, &target, None).await?;
                    }
                }
                return Ok(Some(next));
            }
        }
        Ok(None)
    }

    // Lode retained only part of the feed. Reconstruct the branch's own
    // revisions in ascending order, or the currently recoverable open shelves.
    async fn recover(&self, pool: &SqlitePool) -> Result<()> {
        let c = &self.config;
        if c.kind == Kind::LodeShelf {
            let body = self
                .get("shelves", &[("branch", &c.branch), ("state", "open")])
                .await?;
            for item in body["shelves"].as_array().context("expected shelf list")? {
                ensure!(item["branch"] == c.branch, "unexpected shelf branch");
                enqueue(pool, &self.scope, &shelf(&item["id"], item)?, None).await?;
            }
        } else {
            let mut last = 0;
            loop {
                let body = self
                    .get(
                        "revisions",
                        &[
                            ("branch", &c.branch),
                            ("own", "true"),
                            ("after", &last.to_string()),
                        ],
                    )
                    .await?;
                let rows = body["revisions"]
                    .as_array()
                    .context("expected revision list")?;
                for row in rows {
                    let rev = number(&row["rev"])?;
                    ensure!(
                        rev > last && row["branch"] == c.branch,
                        "invalid revision history"
                    );
                    enqueue(pool, &self.scope, &Target::Revision { rev }, None).await?;
                    last = rev;
                }
                if body["more"] != true {
                    break;
                }
                ensure!(!rows.is_empty(), "non-advancing Lode history");
            }
        }
        Ok(())
    }
}
