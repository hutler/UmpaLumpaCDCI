-- Exact attempts only. Neither ad hoc submissions, reviews nor an early
-- passing step in a pipeline that later fails can be delivered.
CREATE VIEW deliverable AS
SELECT p.project, p.pipeline_id, r.run_id, r.attempt_id, a.path AS package, a.sha256, a.size,
       green.seq AS green_seq, g.rowid AS report_seq, p.created_at AS submitted_at
FROM green JOIN pipelines p USING(pipeline_id)
JOIN runs r USING(pipeline_id)
JOIN game_reports g ON g.run_id=r.run_id AND g.attempt_id=r.attempt_id
JOIN artifacts a ON a.run_id=r.run_id AND a.attempt_id=r.attempt_id AND a.job_id=r.job_id
    AND a.path=json_extract(g.report,'$.build.package') AND a.sha256=g.package_sha256
WHERE p.project IS NOT NULL AND r.current=1 AND r.status='succeeded'
    AND json_extract(g.report,'$.verdict')='passed'
    AND json_extract(g.report,'$.result.status')='passed'
    AND json_extract(g.report,'$.run_id')=r.run_id
    AND json_extract(g.report,'$.attempt_id')=r.attempt_id
    AND json_extract(g.report,'$.build.sha256')=a.sha256
    AND json_extract(g.report,'$.build.size')=a.size
    AND coalesce(json_extract(p.plan,'$.isolated'),0)=0
    AND NOT EXISTS (SELECT 1 FROM json_each(p.plan,'$.sources') s
                    WHERE json_extract(s.value,'$.pr') IS NOT NULL
                       OR json_extract(s.value,'$.shelf') IS NOT NULL);

CREATE TABLE channel_events (
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    previous_id TEXT REFERENCES channel_events(id),
    project TEXT NOT NULL,
    channel TEXT NOT NULL CHECK(channel IN
        ('latest-green','development','qa','playtest','release-candidate')),
    action TEXT NOT NULL CHECK(action IN ('auto','assign','rollback','clear')),
    actor TEXT NOT NULL,
    request_id TEXT UNIQUE,
    fingerprint TEXT,
    pipeline_id TEXT NOT NULL REFERENCES pipelines(pipeline_id),
    run_id TEXT NOT NULL REFERENCES runs(run_id),
    attempt_id TEXT NOT NULL REFERENCES runs(attempt_id),
    package TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    size INTEGER NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec')*1000 AS INTEGER))
);
CREATE INDEX channel_project ON channel_events(project,channel,seq);
CREATE INDEX channel_package ON channel_events(run_id);
CREATE INDEX artifact_hash ON artifacts(sha256);
CREATE TABLE channel_heads (
    project TEXT NOT NULL,
    channel TEXT NOT NULL,
    id TEXT NOT NULL UNIQUE REFERENCES channel_events(id),
    PRIMARY KEY (project,channel)
);
CREATE TRIGGER advance_channel AFTER INSERT ON channel_events BEGIN
    UPDATE channel_events SET previous_id=(
        SELECT id FROM channel_heads WHERE project=NEW.project AND channel=NEW.channel
    ) WHERE seq=NEW.seq;
    DELETE FROM channel_heads WHERE project=NEW.project AND channel=NEW.channel;
    INSERT INTO channel_heads(project,channel,id)
        SELECT NEW.project,NEW.channel,NEW.id WHERE NEW.action!='clear';
END;

CREATE VIEW channel_history AS
SELECT e.*, h.id IS NOT NULL AS active,
       e.action!='clear' AND EXISTS (
           SELECT 1 FROM artifacts a WHERE a.run_id=e.run_id AND a.attempt_id=e.attempt_id
               AND a.path=e.package AND a.sha256=e.sha256 AND a.size=e.size
       ) AS available
FROM channel_events e LEFT JOIN channel_heads h ON h.id=e.id;

-- The run UUID is already unique and stable for an automatic assignment.
-- Preserve completion order for M4 databases. A single pipeline may test
-- multiple packages. Keep all of them in history, last checked one at the head.
INSERT INTO channel_events(id,project,channel,action,actor,pipeline_id,run_id,attempt_id,package,sha256,size,created_at)
SELECT run_id,project,'latest-green','auto','server',pipeline_id,run_id,attempt_id,package,sha256,size,
       coalesce((SELECT max(d.finished_at) FROM diagnostic_attempts d JOIN runs r USING(run_id)
                 WHERE r.pipeline_id=deliverable.pipeline_id),submitted_at)
FROM deliverable ORDER BY green_seq,report_seq;
CREATE TRIGGER automatic_channel AFTER INSERT ON green BEGIN
    INSERT INTO channel_events(id,project,channel,action,actor,pipeline_id,run_id,attempt_id,package,sha256,size)
    SELECT run_id,project,'latest-green','auto','server',pipeline_id,run_id,attempt_id,package,sha256,size
    FROM deliverable WHERE pipeline_id=NEW.pipeline_id ORDER BY report_seq;
END;

-- Commit removal of references before unlinking the blob. Another cleanup
-- resumes interrupted work and rechecks every shared reference.
CREATE TABLE channel_gc (
    project TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    PRIMARY KEY (project,sha256)
);
PRAGMA user_version=9;
