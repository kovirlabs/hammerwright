-- The counts of the last successful run of each "once" kind (the Site
-- maintenance page shows them, D039): files checked, repaired, pages
-- re-rendered, jobs retried, tags purged. One small JSON object per kind,
-- written by the job when it succeeds.
ALTER TABLE engine_job_once
    ADD COLUMN ok_at timestamptz,
    ADD COLUMN ok_summary jsonb;
