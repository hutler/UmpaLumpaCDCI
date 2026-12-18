-- Limit a retry chain including parallel requests and retries of retries.
CREATE TABLE submissions (
    pipeline_id TEXT PRIMARY KEY REFERENCES pipelines(pipeline_id),
    root TEXT NOT NULL REFERENCES pipelines(pipeline_id),
    snapshot TEXT,
    publishing INTEGER NOT NULL
);
CREATE INDEX submission_root ON submissions(root);
CREATE INDEX submission_snapshot ON submissions(snapshot);
PRAGMA user_version=7;
