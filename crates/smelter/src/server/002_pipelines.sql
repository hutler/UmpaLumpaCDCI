CREATE TABLE pipelines (
    pipeline_id TEXT PRIMARY KEY NOT NULL,
    plan TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
ALTER TABLE agents ADD COLUMN capabilities TEXT;
-- M0 gave every job a single run. Multiple attempts keep the same job_id.
ALTER TABLE runs RENAME TO runs_v1;
CREATE TABLE runs (
    run_id TEXT PRIMARY KEY NOT NULL,
    job_id TEXT NOT NULL,
    attempt_id TEXT UNIQUE,
    agent_id TEXT REFERENCES agents(id),
    command TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    status TEXT NOT NULL CHECK (status IN
        ('queued', 'running', 'cancelling', 'succeeded', 'failed', 'cancelled', 'lost')),
    exit_code INTEGER,
    reason TEXT,
    pipeline_id TEXT REFERENCES pipelines(pipeline_id),
    name TEXT,
    capabilities TEXT,
    current INTEGER NOT NULL DEFAULT 1
);
INSERT INTO runs (run_id,job_id,attempt_id,agent_id,command,created_at,status,exit_code,reason)
    SELECT run_id,job_id,attempt_id,agent_id,command,created_at,status,exit_code,reason FROM runs_v1 ORDER BY rowid;
DROP TABLE runs_v1;
CREATE INDEX queue ON runs(status);
CREATE UNIQUE INDEX busy_agent ON runs(agent_id) WHERE status IN ('running','cancelling');
CREATE UNIQUE INDEX current_job ON runs(job_id) WHERE current=1;
CREATE UNIQUE INDEX current_run ON runs(pipeline_id,name) WHERE current=1;
CREATE TABLE dependencies (
    job_id TEXT NOT NULL,
    needs TEXT NOT NULL,
    PRIMARY KEY (job_id, needs)
);
CREATE INDEX dependents ON dependencies(needs);
PRAGMA user_version=2;
