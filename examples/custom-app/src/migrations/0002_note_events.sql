-- Where the `note.published` job (queued by `App::after_job` in each
-- publish's own transaction) records what it saw, and the signup's source
-- (filled in by the data migration `app/0003_signup_source`).
CREATE TABLE app_note_events (
    id bigserial PRIMARY KEY,
    event text NOT NULL,
    note_id text NOT NULL,
    title text,
    at timestamptz NOT NULL DEFAULT now()
);
ALTER TABLE app_signups ADD COLUMN source text;

-- migrate:down
ALTER TABLE app_signups DROP COLUMN source;
DROP TABLE app_note_events;
