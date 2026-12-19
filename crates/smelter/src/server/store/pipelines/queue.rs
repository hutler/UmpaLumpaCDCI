//! A read-only view of the scheduler. Never serialize the raw Hello frame:
//! it may include private checkout URLs and tool locations.
use super::{
    Capabilities, Plan, Result, Row, Store, compatible, extension_support, now_ms, supports_pin,
    unmet,
};
use anyhow::Context;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};

struct Slot {
    id: String,
    busy: bool,
    draining: bool,
    caps: Option<Capabilities>,
}

fn reasons(slots: &[Slot], job: Option<(&Plan, &str)>, blocked: bool) -> Vec<&'static str> {
    if blocked {
        return vec!["dependencies"];
    }
    if slots.is_empty() {
        return vec!["no_agents"];
    }
    let mut missing = BTreeSet::new();
    let mut busy = false;
    for slot in slots {
        match (job, slot.caps.as_ref()) {
            (Some((plan, name)), Some(c)) if compatible(c, plan) => {
                let mut failed = unmet(c, &plan.jobs[name].requires).peekable();
                if failed.peek().is_some() {
                    missing.extend(failed);
                    continue;
                }
                if !slot.draining && !extension_support(c, plan, &plan.jobs[name]) {
                    missing.insert("extension");
                    continue;
                }
            }
            (Some((plan, _)), Some(c)) if c.isolation != plan.isolated => {
                missing.insert("isolation");
                continue;
            }
            (Some(_), _) => {
                missing.insert("protocol");
                continue;
            }
            (None, Some(c)) if c.isolation => {
                missing.insert("isolation");
                continue;
            }
            (None, _) => {} // A legacy agent may run a trusted direct command.
        }
        if slot.draining {
            missing.insert("maintenance");
            continue;
        }
        if !slot.busy {
            return vec!["scheduling"];
        }
        busy = true;
    }
    if busy {
        vec!["busy"]
    } else {
        missing.into_iter().collect()
    }
}

fn public_label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.+".contains(&c))
}

impl Store {
    pub(in crate::server) async fn queue_snapshot(
        &self,
        online: &HashSet<String>,
    ) -> Result<Value> {
        let mut tx = self.readers.begin().await?;
        let mut slots = Vec::new();
        let mut agents = Vec::new();
        let rows = sqlx::query(
            "SELECT a.id,a.capabilities,r.attempt_id,d.agent_id IS NOT NULL AS draining
             FROM agents a LEFT JOIN runs r ON r.agent_id=a.id AND r.status IN ('running','cancelling')
             LEFT JOIN agent_drain d ON d.agent_id=a.id ORDER BY a.id")
            .fetch_all(&mut *tx).await?;
        for row in rows {
            let id: String = row.try_get("id")?;
            if !online.contains(&id) {
                continue;
            }
            let attempt_id: Option<&str> = row.try_get("attempt_id")?;
            let slot = Slot {
                id,
                busy: attempt_id.is_some(),
                draining: row.try_get("draining")?,
                caps: row
                    .try_get::<Option<&str>, _>("capabilities")?
                    .map(serde_json::from_str)
                    .transpose()?,
            };
            let c = slot.caps.as_ref();
            let labels: Vec<_> = c
                .into_iter()
                .flat_map(|c| c.labels.iter())
                .filter(|s| public_label(s))
                .take(64)
                .collect();
            agents.push(json!({"id":slot.id,"busy":slot.busy,"isolation":c.is_some_and(|c|c.isolation),
                "draining":slot.draining,"ready_to_stop":slot.draining && !slot.busy,"attempt_id":attempt_id,
                "os":c.map(|c|c.os.as_str()).filter(|s|public_label(s)).unwrap_or("unknown"),"labels":labels}));
            slots.push(slot);
        }
        let mut plans = HashMap::<String, Plan>::new();
        for row in sqlx::query("SELECT pipeline_id,plan FROM pipelines WHERE pipeline_id IN (SELECT pipeline_id FROM runs WHERE status='queued')")
            .fetch_all(&mut *tx).await? {
            plans.insert(row.try_get("pipeline_id")?, serde_json::from_str(row.try_get("plan")?)?);
        }
        let queued=sqlx::query("SELECT r.run_id,r.created_at,r.pipeline_id,r.name,
            EXISTS(SELECT 1 FROM dependencies d JOIN runs parent ON parent.job_id=d.needs
                WHERE d.job_id=r.job_id AND parent.current=1 AND parent.status!='succeeded') AS blocked
            FROM runs r WHERE r.status='queued' ORDER BY r.rowid")
            .fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let now = now_ms();
        let mut waiting = Vec::with_capacity(queued.len());
        for row in queued {
            let job = match row.try_get::<Option<&str>, _>("pipeline_id")? {
                Some(id) => Some((
                    plans.get(id).context("missing queued plan")?,
                    row.try_get::<&str, _>("name")?,
                )),
                None => None,
            };
            let elapsed = now.saturating_sub(row.try_get("created_at")?).max(0);
            let reasons = reasons(&slots, job, row.try_get("blocked")?);
            let mut item = json!({"run_id":row.try_get::<&str,_>("run_id")?,
                "wait_ms":elapsed,"reasons":reasons});
            if reasons.contains(&"extension")
                && let Some((plan, name)) = job
            {
                // Choose one viable worker. A union over workers can ask for
                // modules already present on every candidate except one.
                let job = &plan.jobs[name];
                let best = slots
                    .iter()
                    .filter(|s| !s.draining)
                    .filter_map(|s| {
                        let c = s.caps.as_ref()?;
                        if !compatible(c, plan) || !super::supports(c, &job.requires) {
                            return None;
                        }
                        let pins: BTreeSet<_> = plan
                            .agent_extensions(job)
                            .filter(|pin| !supports_pin(c, plan, pin))
                            .collect();
                        Some((s, pins))
                    })
                    .min_by_key(|(slot, pins)| (pins.len(), slot.busy));
                if let Some((slot, pins)) = best {
                    item["extension_agent_id"] = json!(slot.id);
                    item["missing_extensions"] = json!(pins);
                    item["extension_wire"] = json!(plan.extension_wire);
                }
            }
            waiting.push(item);
        }
        Ok(json!({"agents":agents,"waiting":waiting}))
    }
}
