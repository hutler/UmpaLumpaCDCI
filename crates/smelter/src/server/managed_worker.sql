-- Local attempt lease and durable receipt identities. No bearer credentials.
CREATE TABLE IF NOT EXISTS m10_origins(pipeline_id TEXT PRIMARY KEY REFERENCES pipelines(pipeline_id),origin TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS m10_worker_leases(
 lease_id TEXT PRIMARY KEY, installation TEXT NOT NULL, project_id TEXT NOT NULL,
 local_project TEXT NOT NULL, executor_id TEXT NOT NULL, version INTEGER NOT NULL,
 job_id TEXT NOT NULL, agent_id TEXT NOT NULL, pipeline_id TEXT NOT NULL,
 run_id TEXT NOT NULL UNIQUE REFERENCES runs(run_id), attempt_id TEXT NOT NULL UNIQUE,
 isolation INTEGER NOT NULL, data_received INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS m10_worker_decisions(
 attempt_id TEXT NOT NULL REFERENCES m10_worker_leases(attempt_id), operation TEXT NOT NULL,
 grant_id TEXT NOT NULL, generation INTEGER NOT NULL, request_id TEXT PRIMARY KEY,
 decision_id TEXT NOT NULL UNIQUE, receipt_id TEXT NOT NULL UNIQUE, acked INTEGER NOT NULL DEFAULT 0,
 UNIQUE(attempt_id,operation)
);
