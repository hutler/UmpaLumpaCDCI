-- Rebuilt at startup from server-owned configuration. No credentials in SQL.
CREATE TABLE check_publishers (
    id TEXT PRIMARY KEY NOT NULL,
    provider TEXT NOT NULL,
    api TEXT NOT NULL,
    fingerprint TEXT NOT NULL
);
CREATE TABLE check_outbox (
    pipeline_id TEXT PRIMARY KEY NOT NULL REFERENCES pipelines(pipeline_id),
    publisher TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    api TEXT NOT NULL,
    target TEXT NOT NULL,
    destination TEXT NOT NULL,
    phase TEXT NOT NULL DEFAULT 'queued' CHECK (phase IN ('queued','pending','done','superseded')),
    -- Committed before each POST. Only a read may resolve an ambiguous write.
    sending TEXT,
    reporter TEXT,
    result TEXT,
    retry_at INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX check_active ON check_outbox(destination) WHERE phase IN ('queued','pending');
CREATE INDEX check_ready ON check_outbox(retry_at) WHERE phase IN ('queued','pending');
PRAGMA user_version=5;
