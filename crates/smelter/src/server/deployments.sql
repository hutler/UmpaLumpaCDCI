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
