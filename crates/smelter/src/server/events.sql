-- Only immutable target identities are retained. The provider body and credentials
-- are never forwarded to an agent or persisted in the event queue.
CREATE TABLE IF NOT EXISTS event_targets (
    scope TEXT NOT NULL,
    target TEXT NOT NULL,
    pipeline_id TEXT REFERENCES pipelines(pipeline_id),
    skipped INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (scope, target)
);
CREATE INDEX IF NOT EXISTS event_pending ON event_targets(scope)
    WHERE pipeline_id IS NULL AND skipped = 0;
CREATE TABLE IF NOT EXISTS event_deliveries (
    scope TEXT NOT NULL,
    delivery_id TEXT NOT NULL,
    target TEXT NOT NULL,
    PRIMARY KEY (scope, delivery_id),
    FOREIGN KEY (scope,target) REFERENCES event_targets(scope,target)
);
CREATE TABLE IF NOT EXISTS event_cursors (
    scope TEXT PRIMARY KEY,
    after_id INTEGER NOT NULL
);
