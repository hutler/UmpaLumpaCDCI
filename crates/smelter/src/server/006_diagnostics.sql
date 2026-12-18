-- Capture the green frontier at submission, before any work can be assigned.
-- A later success must never change the comparison for an older run.
CREATE TABLE diagnostic_history (
    pipeline_id TEXT PRIMARY KEY REFERENCES pipelines(pipeline_id),
    scope TEXT NOT NULL,
    green_limit INTEGER
);

-- For reviews compare successive versions of the same PR/shelf. Neither a
-- different project nor a different trust level may supply the baseline.
CREATE VIEW diagnostic_scopes AS
SELECT pipeline_id, json_array(
    COALESCE(json_extract(plan,'$.isolated'),0),
    CASE
        WHEN project IS NOT NULL THEN 'project:' || project
        WHEN EXISTS (SELECT 1 FROM json_each(plan,'$.sources') s
                     WHERE json_extract(s.value,'$.pr.number') IS NOT NULL
                        OR json_extract(s.value,'$.shelf.id') IS NOT NULL)
        THEN 'review:' || json_array(
            json_extract(plan,'$.jobs'), json_extract(plan,'$.parameters'),
            (SELECT json_group_array(json_array(
                json_extract(s.value,'$.kind'), json_extract(s.value,'$.url'),
                json_extract(s.value,'$.branch'), json_extract(s.value,'$.path'),
                json_extract(s.value,'$.pr.number'), json_extract(s.value,'$.shelf.id')
            )) FROM json_each(plan,'$.sources') s))
        ELSE 'config:' || coalesce(json_extract(plan,'$.config_hash'),pipeline_id)
    END
) AS scope FROM pipelines;

-- M2 has no record of the frontier at submission. Compare legacy rows in
-- original queue order rather than inventing a completion timestamp.
INSERT INTO diagnostic_history(pipeline_id,scope)
SELECT pipeline_id,scope FROM diagnostic_scopes;

CREATE TRIGGER record_frontier AFTER INSERT ON pipelines BEGIN
    INSERT INTO diagnostic_history(pipeline_id,scope,green_limit)
    SELECT pipeline_id,scope,coalesce((SELECT max(seq) FROM green),0)
    FROM diagnostic_scopes WHERE pipeline_id=NEW.pipeline_id;
END;

CREATE TABLE diagnostic_attempts (
    run_id TEXT PRIMARY KEY REFERENCES runs(run_id),
    started_at INTEGER,
    finished_at INTEGER,
    raw_baseline TEXT REFERENCES runs(run_id)
);

CREATE TRIGGER record_attempt AFTER INSERT ON runs BEGIN
    INSERT INTO diagnostic_attempts(run_id,raw_baseline)
    VALUES(NEW.run_id, CASE WHEN NEW.pipeline_id IS NULL THEN (
        SELECT r.run_id FROM runs r LEFT JOIN diagnostic_attempts a USING(run_id)
        WHERE r.pipeline_id IS NULL AND r.status='succeeded' AND r.command=NEW.command
        ORDER BY a.finished_at DESC, r.rowid DESC LIMIT 1
    ) END);
END;

CREATE TRIGGER time_attempt AFTER UPDATE OF status ON runs
WHEN NEW.status!=OLD.status BEGIN
    UPDATE diagnostic_attempts SET
        started_at=CASE WHEN NEW.status='running'
            THEN cast(unixepoch('subsec')*1000 AS INTEGER) ELSE started_at END,
        finished_at=CASE WHEN NEW.status IN ('failed','lost','cancelled','succeeded')
            THEN cast(unixepoch('subsec')*1000 AS INTEGER) ELSE finished_at END
    WHERE run_id=NEW.run_id;
END;
PRAGMA user_version=6;
