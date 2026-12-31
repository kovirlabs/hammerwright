-- Legal holds (spec v1.3; docs: "Retention and legal holds"): while a hold
-- stands, what it names cannot be deleted by anything that goes through
-- this database. The stores' own migrations (forms/0005_retention,
-- content/0011_legal_holds) put triggers on their tables that ask here, so
-- a delete path written later is refused without knowing about holds.
--
-- Not `engine_publish_holds` (embargoes) nor the moderation queue's `held`.
--
-- A hold is never deleted, only lifted: who held what, why and until when
-- stays on record.
--
-- Expand-only: a new table and functions. Cell-local (D040).
CREATE TABLE engine_legal_holds (
    id bigserial PRIMARY KEY,
    name text NOT NULL CHECK (length(btrim(name)) BETWEEN 1 AND 100),
    reason text NOT NULL CHECK (length(btrim(reason)) BETWEEN 1 AND 2000),
    -- form: a form and all its submissions, also later ones;
    -- submission: one submission; item: one content item.
    kind text NOT NULL CHECK (kind IN ('form', 'submission', 'item')),
    -- The form's name, or the content type.
    target_type text NOT NULL CHECK (length(target_type) BETWEEN 1 AND 64),
    -- The submission's or item's id.
    target_id bigint,
    set_by text NOT NULL,
    set_at timestamptz NOT NULL DEFAULT now(),
    lifted_by text,
    lifted_at timestamptz,
    CHECK ((kind = 'form') = (target_id IS NULL)),
    CHECK ((lifted_by IS NULL) = (lifted_at IS NULL))
);
-- Every delete's look-up; and a name is used once per target at a time.
CREATE UNIQUE INDEX engine_legal_holds_standing
    ON engine_legal_holds (target_type, kind, coalesce(target_id, 0), lower(name))
    WHERE lifted_at IS NULL;

-- Setting a hold and deleting what it names cannot cross: a hold takes its
-- target's lock alone, a delete shares it, both until they commit. So a
-- delete either commits first (and whoever sets the hold finds the row
-- gone), or waits and sees the hold. A form and its submissions have one lock.
CREATE FUNCTION engine_legal_hold_key(k text, t text, i bigint) RETURNS bigint
    LANGUAGE sql IMMUTABLE
    AS $$ SELECT hashtextextended('engine_legal_hold:' || CASE k
        WHEN 'item' THEN 'item:' || t || ':' || i ELSE 'form:' || t END, 0) $$;

-- Whether a hold stands on the target (for a submission, also its form's),
-- sharing the target's lock. The caller is a delete.
CREATE FUNCTION engine_legal_held(k text, t text, i bigint) RETURNS boolean
    LANGUAGE plpgsql VOLATILE
    AS $$
BEGIN
    PERFORM pg_advisory_xact_lock_shared(engine_legal_hold_key(k, t, i));
    -- A statement of its own: it sees what committed while this waited.
    RETURN EXISTS (SELECT 1 FROM engine_legal_holds h
        WHERE h.lifted_at IS NULL AND h.target_type = t
          AND ((h.kind = k AND h.target_id IS NOT DISTINCT FROM i)
               OR (k = 'submission' AND h.kind = 'form')));
END
$$;

-- The one refusal: SQLSTATE HW001 (engine_lifecycle::holds::refusal).
CREATE FUNCTION engine_legal_hold_refuse(what text) RETURNS void
    LANGUAGE plpgsql
    AS $$
BEGIN
    RAISE EXCEPTION '% is under a legal hold: it cannot be deleted until the hold is lifted', what
        USING ERRCODE = 'HW001';
END
$$;

CREATE FUNCTION engine_legal_holds_guard() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        PERFORM pg_advisory_xact_lock(
            engine_legal_hold_key(NEW.kind, NEW.target_type, NEW.target_id));
        RETURN NEW;
    END IF;
    IF TG_OP = 'UPDATE' THEN
        IF OLD.lifted_at IS NULL AND NEW.lifted_at IS NOT NULL
           AND (to_jsonb(NEW) - 'lifted_at' - 'lifted_by')
             = (to_jsonb(OLD) - 'lifted_at' - 'lifted_by') THEN
            RETURN NEW;
        END IF;
    END IF;
    RAISE EXCEPTION 'engine_legal_holds: a hold can only be lifted (% refused)', TG_OP;
END
$$;
CREATE TRIGGER engine_legal_holds_guard
    BEFORE INSERT OR UPDATE OR DELETE ON engine_legal_holds
    FOR EACH ROW EXECUTE FUNCTION engine_legal_holds_guard();
CREATE TRIGGER engine_legal_holds_no_truncate
    BEFORE TRUNCATE ON engine_legal_holds
    FOR EACH STATEMENT EXECUTE FUNCTION engine_legal_holds_guard();

-- migrate:down
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM engine_legal_holds WHERE lifted_at IS NULL) THEN
        RAISE EXCEPTION 'legal holds stand: lift them before undoing this migration';
    END IF;
END
$$;
DROP TABLE engine_legal_holds;
DROP FUNCTION engine_legal_holds_guard();
DROP FUNCTION engine_legal_hold_refuse(text);
DROP FUNCTION engine_legal_held(text, text, bigint);
DROP FUNCTION engine_legal_hold_key(text, text, bigint);
