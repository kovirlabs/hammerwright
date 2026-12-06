-- The moderation queue (DECISIONS.md, "Uploads: user-content origin,
-- scans, quarantine and moderation"). A held submission has had none of
-- its effects (receipts, notifications, app hooks) until a moderator
-- publishes it; a rejected one never has them.
ALTER TABLE engine_form_submissions
    ADD COLUMN status text NOT NULL DEFAULT 'published'
        CHECK (status IN ('held', 'published', 'rejected')),
    -- Why it was held: `first_posts` (a new account) or `form` (the form
    -- holds every post).
    ADD COLUMN held_reason text CHECK (held_reason IN ('first_posts', 'form')),
    ADD COLUMN decided_by bigint,
    ADD COLUMN decided_at timestamptz;
CREATE INDEX engine_form_submissions_held ON engine_form_submissions (id)
    WHERE status = 'held';
