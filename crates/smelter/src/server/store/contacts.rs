//! Contact history is diagnostic only. Never feed an offline agent to dispatch.
use super::{Store, now_ms};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

const CHECKPOINT: Duration = Duration::from_secs(10);

struct Live {
    seen: i64,
    next: Instant,
    dirty: bool,
}

#[derive(Default)]
pub(super) struct Contacts(Mutex<HashMap<String, Live>>);

impl Contacts {
    // At most one authenticated session for a given ID owns the entry.
    fn record(&self, id: &str, seen: i64, now: Instant) -> bool {
        let mut live = self.0.lock().unwrap();
        let item = live.entry(id.to_owned()).or_insert(Live {
            seen,
            next: now,
            dirty: false,
        });
        item.seen = seen;
        item.dirty = true;
        if now < item.next {
            return false;
        }
        item.next = now + CHECKPOINT;
        true
    }
}

impl Store {
    pub(in crate::server) fn last_contact(&self, id: &str, saved: Option<i64>) -> Option<i64> {
        self.contacts
            .0
            .lock()
            .unwrap()
            .get(id)
            .map(|c| c.seen)
            .or(saved)
    }

    // A telemetry failure must not disconnect a worker or terminate its build.
    async fn save_contact(&self, id: &str, seen: i64) -> bool {
        let result = sqlx::query(
            "INSERT INTO agent_contacts(agent_id,last_seen_ms) VALUES (?,?)
             ON CONFLICT(agent_id) DO UPDATE SET last_seen_ms=excluded.last_seen_ms",
        )
        .bind(id)
        .bind(seen)
        .execute(&self.pool)
        .await;
        if let Err(error) = result {
            eprintln!("cannot save last contact for agent {id}: {error}");
            return false;
        }
        true
    }

    pub(in crate::server) async fn contact_received(&self, id: &str) {
        let seen = now_ms();
        if self.contacts.record(id, seen, Instant::now())
            && self.save_contact(id, seen).await
            && let Some(live) = self.contacts.0.lock().unwrap().get_mut(id)
        {
            live.dirty = false;
        }
    }

    pub(in crate::server) async fn end_contact(&self, id: &str) {
        // Never substitute the time of socket close / lease expiry for the last frame.
        let last = self.contacts.0.lock().unwrap().remove(id);
        if let Some(item) = last.filter(|c| c.dirty) {
            self.save_contact(id, item.seen).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[tokio::test]
    async fn schema_nine_upgrade_has_unknown_contacts_until_first_frame() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let old = Store::open(dir.path()).await?;
        let registration = old.register(&old.issue().await?.token).await?.unwrap();
        let id = &registration.agent_id;
        // Simulate the schema before contact history. Registration is not a heartbeat.
        sqlx::query("DROP TABLE agent_contacts")
            .execute(&old.pool)
            .await?;
        old.pool.close().await;
        let db = Store::open(dir.path()).await?;
        let before = db.queue_snapshot(&Default::default()).await?;
        assert_eq!(before["agents"], serde_json::json!([]));
        let item = &before["offline_agents"][0];
        assert_eq!(item["id"], id.as_str());
        assert!(item["last_seen_ms"].is_null());
        assert_eq!(item.as_object().unwrap().len(), 4);
        db.contact_received(id).await;
        let first = db.last_contact(id, None).unwrap();
        assert!(first > 0);
        assert!(!db.contacts.record(id, first + 1, Instant::now()));
        let live = db.queue_snapshot(&[id.clone()].into()).await?;
        assert_eq!(live["agents"][0]["last_seen_ms"], first + 1);
        assert_eq!(live["offline_total"], 0);
        db.end_contact(id).await;
        db.pool.close().await;
        let reopened = Store::open(dir.path()).await?;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("PRAGMA user_version")
                .fetch_one(&reopened.pool)
                .await?,
            9
        );
        assert_eq!(
            reopened.agent(&registration.token).await?.as_ref(),
            Some(id)
        );
        let offline = reopened.queue_snapshot(&Default::default()).await?;
        assert_eq!(offline["offline_agents"][0]["last_seen_ms"], first + 1);
        Ok(())
    }

    #[tokio::test]
    async fn offline_history_is_bounded_and_excludes_live_slots() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Store::open(dir.path()).await?;
        sqlx::raw_sql(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<60)
             INSERT INTO agents(id,digest) SELECT i,'revoked:' || i FROM n;
             INSERT INTO agent_contacts SELECT id,CAST(id AS INTEGER) FROM agents;
             UPDATE agents SET digest='active' WHERE id='60';",
        )
        .execute(&db.pool)
        .await?;
        let queue = db.queue_snapshot(&["60".into()].into()).await?;
        assert_eq!(queue["offline_total"], 59);
        assert_eq!(queue["offline_agents"].as_array().unwrap().len(), 50);
        assert_eq!(queue["offline_agents"][0]["id"], "59");
        assert_eq!(queue["offline_agents"][0]["revoked"], true);
        assert_eq!(queue["agents"].as_array().unwrap().len(), 1);
        Ok(())
    }

    #[test]
    fn checkpoint_rate_is_bounded_even_when_clock_moves_backwards() {
        let contacts = Contacts::default();
        let start = Instant::now();
        let mut writes = 0;
        for ms in 0..30_000 {
            if contacts.record("a", -(ms as i64), start + Duration::from_millis(ms)) {
                writes += 1;
            }
        }
        assert_eq!(writes, 3);
        assert!(contacts.record("b", 1, start));
    }
}
