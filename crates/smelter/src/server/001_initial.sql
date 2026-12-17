CREATE TABLE IF NOT EXISTS enrollments (
    digest TEXT PRIMARY KEY NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS agents (
    id TEXT PRIMARY KEY NOT NULL,
    digest TEXT NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS runs (
    run_id TEXT PRIMARY KEY NOT NULL,
    job_id TEXT NOT NULL UNIQUE,
    attempt_id TEXT UNIQUE,
    agent_id TEXT REFERENCES agents(id),
    command TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    status TEXT NOT NULL CHECK (status IN
        ('queued', 'running', 'cancelling', 'succeeded', 'failed', 'cancelled', 'lost')),
    exit_code INTEGER,
    reason TEXT
);
CREATE INDEX IF NOT EXISTS queue ON runs(status);
CREATE UNIQUE INDEX IF NOT EXISTS busy_agent ON runs(agent_id)
    WHERE status IN ('running', 'cancelling');
PRAGMA user_version = 1;
