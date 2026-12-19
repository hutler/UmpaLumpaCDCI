-- Append-only history, independent of channel assignment history.
CREATE TABLE IF NOT EXISTS deployment_events (
 seq INTEGER PRIMARY KEY,
 project TEXT NOT NULL,
 target TEXT NOT NULL,
 assignment TEXT NOT NULL REFERENCES channel_events(id),
 fingerprint TEXT NOT NULL,
 revision TEXT NOT NULL,
 operation TEXT NOT NULL,
 actor TEXT NOT NULL,
 status TEXT NOT NULL,
 remote_id TEXT,
 created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec')*1000 AS INTEGER))
);
CREATE INDEX IF NOT EXISTS deployment_history ON deployment_events(project,target,seq);
CREATE INDEX IF NOT EXISTS deployment_attempt ON deployment_events(project,target,assignment,seq);
CREATE INDEX IF NOT EXISTS deployment_project ON deployment_events(project,seq);
CREATE INDEX IF NOT EXISTS deployment_operation ON deployment_events(operation,seq);

-- Additive tables leave the 1.0.5 event format readable on rollback.
CREATE TABLE IF NOT EXISTS deployment_bindings (
 operation TEXT PRIMARY KEY,
 scope TEXT NOT NULL,
 extension TEXT
);
CREATE INDEX IF NOT EXISTS deployment_receiver ON deployment_bindings(scope,operation);
CREATE INDEX IF NOT EXISTS deployment_pending ON deployment_events(fingerprint,operation)
 WHERE status='pending';
CREATE TABLE IF NOT EXISTS deployment_detail (
 seq INTEGER PRIMARY KEY REFERENCES deployment_events(seq),
 phase TEXT,
 reason TEXT,
 projection INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS deployment_approvals (
 request_id TEXT PRIMARY KEY,
 fingerprint TEXT NOT NULL,
 response TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS deployment_heartbeats (
 operation TEXT PRIMARY KEY,
 last_seen INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS deployment_catalogs (
 project TEXT PRIMARY KEY,
 signature TEXT NOT NULL,
 revision TEXT NOT NULL
);
CREATE VIEW IF NOT EXISTS deployment_log AS
 SELECT d.*,c.sha256,c.run_id,c.attempt_id,x.phase,x.reason,
        coalesce(x.projection,0) AS projection
 FROM deployment_events d JOIN channel_events c ON d.assignment=c.id
 LEFT JOIN deployment_detail x ON x.seq=d.seq;
