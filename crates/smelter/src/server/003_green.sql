-- Completion order, including when two producers finish within one millisecond.
CREATE TABLE green (
    seq INTEGER PRIMARY KEY,
    pipeline_id TEXT NOT NULL UNIQUE REFERENCES pipelines(pipeline_id)
);
-- Older schemas did not record finish times. Retain the original submission
-- order among successful pre-migration pipelines.
INSERT INTO green(pipeline_id)
SELECT p.pipeline_id FROM pipelines p
WHERE NOT EXISTS (SELECT 1 FROM runs r WHERE r.pipeline_id=p.pipeline_id
                  AND r.current=1 AND r.status!='succeeded')
ORDER BY p.rowid;

CREATE TRIGGER mark_green AFTER UPDATE OF status ON runs
WHEN NEW.status='succeeded' AND NEW.pipeline_id IS NOT NULL AND NEW.current=1
BEGIN
    INSERT INTO green(pipeline_id)
    SELECT NEW.pipeline_id
    WHERE NOT EXISTS (SELECT 1 FROM runs r WHERE r.pipeline_id=NEW.pipeline_id
                      AND r.current=1 AND r.status!='succeeded');
END;
PRAGMA user_version=3;
