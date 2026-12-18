-- Freeze the verdict and the exact baseline before dependants are unblocked.
-- A null report marks rejected input, never a successful game run.
CREATE TABLE game_reports (
    run_id TEXT PRIMARY KEY REFERENCES runs(run_id),
    attempt_id TEXT NOT NULL UNIQUE REFERENCES runs(attempt_id),
    package_sha256 TEXT,
    comparison_key TEXT,
    report TEXT
);
CREATE INDEX game_package ON game_reports(package_sha256);
PRAGMA user_version=8;
