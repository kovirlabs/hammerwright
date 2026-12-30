-- How long a form's submissions are kept (spec v1.3; docs: "Retention and
-- legal holds"), which files came with them, and legal holds on them.
--
-- Expand-only: new tables, an index, functions and triggers. An older
-- node's inserts fill the file links too (a trigger does).

-- The rule in force, one row per form that has one. A `retention_days` in
-- a form file is a wish until someone who was shown what it would delete
-- confirms it: that writes this row (`source` file). No row: kept forever.
-- A rule outlives its form, as the submissions do.
CREATE TABLE engine_form_retention (
    form text PRIMARY KEY CHECK (length(form) BETWEEN 1 AND 64),
    days integer NOT NULL CHECK (days BETWEEN 1 AND 36500),
    source text NOT NULL CHECK (source IN ('admin', 'file')),
    set_by text NOT NULL,
    set_at timestamptz NOT NULL DEFAULT now(),
    -- Deleted by the cleanup and not yet in the audit log: a run that dies
    -- between two batches leaves its count to the next one.
    removed bigint NOT NULL DEFAULT 0
);
CREATE INDEX engine_form_submissions_age ON engine_form_submissions (form, created_at);

-- The files uploaded with a submission. When it is deleted, by whichever
-- path, its links lose their submission; the cleanup then deletes the
-- files nothing else uses. (No foreign key to engine_media: the `media`
-- feature may be absent.)
CREATE TABLE engine_form_files (
    id bigserial PRIMARY KEY,
    media_id bigint NOT NULL,
    submission_id bigint REFERENCES engine_form_submissions (id) ON DELETE SET NULL,
    UNIQUE (submission_id, media_id)
);
CREATE INDEX engine_form_files_media ON engine_form_files (media_id);
CREATE INDEX engine_form_files_orphans ON engine_form_files (id) WHERE submission_id IS NULL;

CREATE FUNCTION engine_form_files_link() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    INSERT INTO engine_form_files (submission_id, media_id)
        SELECT NEW.id, (v ->> 'media_id')::bigint FROM jsonb_each(NEW.data) AS e (k, v)
        WHERE jsonb_typeof(v) = 'object' AND jsonb_typeof(v -> 'media_id') = 'number'
        ON CONFLICT DO NOTHING;
    RETURN NULL;
END
$$;
CREATE TRIGGER engine_form_submissions_files
    AFTER INSERT ON engine_form_submissions
    FOR EACH ROW WHEN (NEW.data @? '$.*.media_id') EXECUTE FUNCTION engine_form_files_link();
INSERT INTO engine_form_files (submission_id, media_id)
    SELECT s.id, (e.v ->> 'media_id')::bigint
    FROM engine_form_submissions s, jsonb_each(s.data) AS e (k, v)
    WHERE s.data @? '$.*.media_id'
      AND jsonb_typeof(e.v) = 'object' AND jsonb_typeof(e.v -> 'media_id') = 'number'
    ON CONFLICT DO NOTHING;

-- Legal holds (lifecycle/0005_legal_holds). A held submission is not
-- deleted, nor are its values, form or date changed; a moderator can still
-- decide it.
CREATE FUNCTION engine_form_submissions_hold() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF engine_legal_held('submission', OLD.form, OLD.id) THEN
        PERFORM engine_legal_hold_refuse('submission #' || OLD.id);
    END IF;
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER engine_form_submissions_hold
    BEFORE DELETE OR UPDATE OF id, form, data, created_at, deleted ON engine_form_submissions
    FOR EACH ROW EXECUTE FUNCTION engine_form_submissions_hold();

-- A form made in the admin stays while it or one of its submissions is
-- held: its definition says what the values mean.
CREATE FUNCTION engine_forms_hold() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF engine_legal_held('form', OLD.name, NULL)
       OR EXISTS (SELECT 1 FROM engine_legal_holds
                  WHERE lifted_at IS NULL AND target_type = OLD.name AND kind = 'submission') THEN
        PERFORM engine_legal_hold_refuse('the form `' || OLD.name || '` or one of its submissions');
    END IF;
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER engine_forms_hold
    BEFORE DELETE OR UPDATE OF name ON engine_forms
    FOR EACH ROW EXECUTE FUNCTION engine_forms_hold();

CREATE FUNCTION engine_forms_hold_truncate() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM engine_legal_holds
               WHERE lifted_at IS NULL AND kind IN ('form', 'submission')) THEN
        PERFORM engine_legal_hold_refuse('something in ' || TG_TABLE_NAME);
    END IF;
    RETURN NULL;
END
$$;
CREATE TRIGGER engine_form_submissions_hold_truncate
    BEFORE TRUNCATE ON engine_form_submissions
    FOR EACH STATEMENT EXECUTE FUNCTION engine_forms_hold_truncate();
CREATE TRIGGER engine_forms_hold_truncate
    BEFORE TRUNCATE ON engine_forms
    FOR EACH STATEMENT EXECUTE FUNCTION engine_forms_hold_truncate();

-- A held submission's files are part of it.
CREATE FUNCTION engine_form_files_hold() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
DECLARE
    s record;
BEGIN
    FOR s IN SELECT b.id, b.form FROM engine_form_files f
             JOIN engine_form_submissions b ON b.id = f.submission_id
             WHERE f.media_id = OLD.id ORDER BY b.form, b.id
    LOOP
        IF engine_legal_held('submission', s.form, s.id) THEN
            PERFORM engine_legal_hold_refuse('file #' || OLD.id || ' of submission #' || s.id);
        END IF;
    END LOOP;
    RETURN OLD;
END
$$;
-- `engine_media` may be made after this (or never): `engine migrate` calls
-- this after every run.
CREATE FUNCTION engine_form_files_ensure() RETURNS void
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF to_regclass('engine_media') IS NOT NULL
       AND NOT EXISTS (SELECT 1 FROM pg_trigger WHERE tgrelid = to_regclass('engine_media')
                       AND tgname = 'engine_media_form_hold') THEN
        CREATE TRIGGER engine_media_form_hold BEFORE DELETE ON engine_media
            FOR EACH ROW EXECUTE FUNCTION engine_form_files_hold();
    END IF;
END
$$;
REVOKE EXECUTE ON FUNCTION engine_form_files_ensure() FROM PUBLIC;
SELECT engine_form_files_ensure();

-- migrate:down
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM engine_legal_holds
               WHERE lifted_at IS NULL AND kind IN ('form', 'submission')) THEN
        RAISE EXCEPTION 'legal holds on forms stand: lift them before undoing this migration';
    END IF;
END
$$;
DROP FUNCTION engine_form_files_ensure();
DROP FUNCTION engine_form_files_hold() CASCADE;
DROP FUNCTION engine_forms_hold_truncate() CASCADE;
DROP FUNCTION engine_forms_hold() CASCADE;
DROP FUNCTION engine_form_submissions_hold() CASCADE;
DROP FUNCTION engine_form_files_link() CASCADE;
DROP TABLE engine_form_files;
DROP INDEX engine_form_submissions_age;
DROP TABLE engine_form_retention;
