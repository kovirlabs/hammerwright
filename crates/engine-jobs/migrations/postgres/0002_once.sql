-- Jobs queued "once at a time, then not again for a while" (the Site
-- maintenance page, D039): one row per kind, locked while a new one is
-- queued, so two requests at once can't both queue it. `job_id` has no
-- foreign key: the hourly cleanup removes finished jobs, and a row whose
-- job is gone just means "not queued or running".
CREATE TABLE engine_job_once (
    kind text PRIMARY KEY CHECK (kind ~ '^[a-z][a-z0-9_.-]{0,63}$'),
    job_id bigint,
    queued_at timestamptz NOT NULL DEFAULT 'epoch',
    queued_by text
);
