-- Consent records (spec v1.3, "Privacy tooling"; docs: "Forms"): what a
-- person was asked, in the words they saw, and what they answered. In the
-- site's database, beside the submissions. Expand-only: a new table, a
-- column with a default, functions and triggers. Cell-local (D040).

-- The checkbox fields of a form made in the admin that are consents:
-- {"<field>": "<purpose>"}. Beside the definition and not in it, which an
-- older node must be able to read.
ALTER TABLE engine_forms ADD COLUMN consents jsonb NOT NULL DEFAULT '{}';

-- One row per answer and per withdrawal, never changed. The newest row by
-- `at` of a subject and purpose is what holds now.
CREATE TABLE engine_consents (
    id bigserial PRIMARY KEY,
    -- Whose consent: the address given in the form, in lower case; without
    -- one `user:<account>`, else `post:<the post's key>`.
    subject text NOT NULL,
    purpose text NOT NULL CHECK (purpose ~ '^[a-z][a-z0-9_-]{0,39}$'),
    state text NOT NULL CHECK (state IN ('given', 'not_given', 'withdrawn')),
    -- The exact words beside the box, and the language of the page.
    wording text,
    lang text,
    form text NOT NULL,
    -- The post it came with. An answer outlives its submission: retention
    -- deletes what was written, not the proof of what was agreed to.
    submission_id bigint REFERENCES engine_form_submissions (id) ON DELETE SET NULL,
    post_key text,
    user_id bigint,
    -- A withdrawal: who recorded it (`self`, or the administrator).
    recorded_by text,
    -- When the person sent it; `recorded_at` is later for a post that
    -- waited in the outage spool.
    at timestamptz NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((state = 'withdrawn') = (recorded_by IS NOT NULL)),
    CHECK (state = 'withdrawn' OR wording IS NOT NULL),
    -- A replayed post records its answers once.
    UNIQUE (post_key, purpose)
);
CREATE INDEX engine_consents_subject ON engine_consents (subject, purpose, at DESC, id DESC);
CREATE INDEX engine_consents_user ON engine_consents (user_id, purpose, at DESC, id DESC)
    WHERE user_id IS NOT NULL;
CREATE INDEX engine_consents_purpose ON engine_consents (purpose, id DESC);
CREATE INDEX engine_consents_submission ON engine_consents (submission_id)
    WHERE submission_id IS NOT NULL;

-- A record is not rewritten, and a legal hold on its form or submission
-- keeps it.
CREATE FUNCTION engine_consents_keep() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        RAISE EXCEPTION 'a consent record is not changed: add a new one';
    END IF;
    IF engine_legal_held('submission', OLD.form, OLD.submission_id) THEN
        PERFORM engine_legal_hold_refuse('consent record #' || OLD.id);
    END IF;
    RETURN OLD;
END
$$;
CREATE TRIGGER engine_consents_keep
    BEFORE DELETE OR UPDATE OF id, subject, purpose, state, wording, lang, form, post_key, user_id, at, recorded_at
    ON engine_consents
    FOR EACH ROW EXECUTE FUNCTION engine_consents_keep();
CREATE TRIGGER engine_consents_hold_truncate
    BEFORE TRUNCATE ON engine_consents
    FOR EACH STATEMENT EXECUTE FUNCTION engine_forms_hold_truncate();

-- An answer in a post that was never published doesn't count, and must not
-- start to when the post is deleted.
CREATE FUNCTION engine_form_submissions_consents() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    DELETE FROM engine_consents WHERE submission_id = OLD.id;
    RETURN OLD;
END
$$;
CREATE TRIGGER engine_form_submissions_consents
    BEFORE DELETE ON engine_form_submissions
    FOR EACH ROW WHEN (OLD.status <> 'published')
    EXECUTE FUNCTION engine_form_submissions_consents();

-- migrate:down
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM engine_legal_holds
               WHERE lifted_at IS NULL AND kind IN ('form', 'submission')) THEN
        RAISE EXCEPTION 'legal holds on forms stand: lift them before undoing this migration';
    END IF;
END
$$;
DROP FUNCTION engine_form_submissions_consents() CASCADE;
DROP TABLE engine_consents;
DROP FUNCTION engine_consents_keep();
ALTER TABLE engine_forms DROP COLUMN consents;
