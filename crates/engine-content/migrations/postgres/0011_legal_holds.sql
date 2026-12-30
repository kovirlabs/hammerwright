-- Legal holds on content items (lifecycle/0005_legal_holds; docs:
-- "Retention and legal holds"). A held item can be edited, published and
-- unpublished; it cannot be deleted, and none of its versions is lost:
-- its revisions stay as they are, and a staged draft (D053), which is
-- replaced in place by the next save, is copied before it goes.
--
-- Expand-only: a new table, functions and triggers.

-- Staged drafts replaced, published or discarded while their item was held.
-- They stay until the item itself is deleted.
CREATE TABLE engine_held_drafts (
    item_type text NOT NULL,
    item_id bigint NOT NULL,
    version integer NOT NULL,
    base_version integer NOT NULL,
    slug text NOT NULL,
    fields jsonb NOT NULL,
    source_version integer,
    author text,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    kept_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (item_type, item_id, version)
);

-- On every content table; TG_ARGV[0] is the type's name.
CREATE FUNCTION engine_item_hold() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF TG_OP = 'TRUNCATE' THEN
        IF EXISTS (SELECT 1 FROM engine_legal_holds
                   WHERE lifted_at IS NULL AND kind = 'item' AND target_type = TG_ARGV[0]) THEN
            PERFORM engine_legal_hold_refuse('something in ' || TG_TABLE_NAME);
        END IF;
        RETURN NULL;
    END IF;
    IF engine_legal_held('item', TG_ARGV[0], OLD.id) THEN
        PERFORM engine_legal_hold_refuse(TG_ARGV[0] || ' #' || OLD.id);
    END IF;
    IF TG_OP = 'DELETE' THEN
        DELETE FROM engine_held_drafts WHERE item_type = TG_ARGV[0] AND item_id = OLD.id;
        RETURN OLD;
    END IF;
    RETURN NEW;
END
$$;

CREATE FUNCTION engine_revisions_hold() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF TG_OP = 'TRUNCATE' THEN
        IF EXISTS (SELECT 1 FROM engine_legal_holds WHERE lifted_at IS NULL AND kind = 'item') THEN
            PERFORM engine_legal_hold_refuse('something in ' || TG_TABLE_NAME);
        END IF;
        RETURN NULL;
    END IF;
    IF engine_legal_held('item', OLD.content_type, OLD.item_id) THEN
        PERFORM engine_legal_hold_refuse(
            'version ' || OLD.version || ' of ' || OLD.content_type || ' #' || OLD.item_id);
    END IF;
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER engine_revisions_hold
    BEFORE UPDATE OR DELETE ON engine_revisions
    FOR EACH ROW EXECUTE FUNCTION engine_revisions_hold();
CREATE TRIGGER engine_revisions_hold_truncate
    BEFORE TRUNCATE ON engine_revisions
    FOR EACH STATEMENT EXECUTE FUNCTION engine_revisions_hold();

CREATE FUNCTION engine_staged_drafts_hold() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF engine_legal_held('item', OLD.item_type, OLD.item_id) THEN
        INSERT INTO engine_held_drafts (item_type, item_id, version, base_version, slug,
                fields, source_version, author, created_at, updated_at)
            VALUES (OLD.item_type, OLD.item_id, OLD.version, OLD.base_version, OLD.slug,
                OLD.fields, OLD.source_version, OLD.author, OLD.created_at, OLD.updated_at)
            ON CONFLICT DO NOTHING;
    END IF;
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER engine_staged_drafts_hold
    BEFORE UPDATE OR DELETE ON engine_staged_drafts
    FOR EACH ROW EXECUTE FUNCTION engine_staged_drafts_hold();

-- Kept drafts go with their item only.
CREATE FUNCTION engine_held_drafts_hold() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF engine_legal_held('item', OLD.item_type, OLD.item_id) THEN
        PERFORM engine_legal_hold_refuse('a draft of ' || OLD.item_type || ' #' || OLD.item_id);
    END IF;
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER engine_held_drafts_hold
    BEFORE UPDATE OR DELETE ON engine_held_drafts
    FOR EACH ROW EXECUTE FUNCTION engine_held_drafts_hold();

-- The content types' tables come from the site's own migrations, so
-- `engine migrate` calls this after every run, like engine_records_ensure
-- (and after it: the trigger names the `deleted` column).
CREATE FUNCTION engine_item_holds_ensure() RETURNS integer
    LANGUAGE plpgsql
    AS $$
DECLARE
    t record;
    n integer := 0;
BEGIN
    FOR t IN
        -- The type's name is the change trigger's argument.
        SELECT c.oid::regclass AS tab, c.relname,
               convert_from(substring(g.tgargs FROM 1 FOR length(g.tgargs) - 1), 'UTF8') AS ty
        FROM pg_class c
        JOIN pg_namespace s ON s.oid = c.relnamespace AND s.nspname = current_schema()
        JOIN pg_trigger g ON g.tgrelid = c.oid AND g.tgname = c.relname || '_changes'
            AND g.tgnargs = 1
        WHERE c.relkind = 'r' AND c.relname LIKE 'content\_%'
          AND EXISTS (SELECT 1 FROM pg_attribute a
                      WHERE a.attrelid = c.oid AND a.attname = 'deleted' AND NOT a.attisdropped)
          AND NOT EXISTS (SELECT 1 FROM pg_trigger h
                      WHERE h.tgrelid = c.oid AND h.tgname = 'engine_item_hold')
        ORDER BY c.relname
    LOOP
        EXECUTE format('CREATE TRIGGER engine_item_hold BEFORE DELETE OR UPDATE OF id, deleted
            ON %s FOR EACH ROW EXECUTE FUNCTION engine_item_hold(%L)', t.tab, t.ty);
        EXECUTE format('CREATE TRIGGER engine_item_hold_truncate BEFORE TRUNCATE
            ON %s FOR EACH STATEMENT EXECUTE FUNCTION engine_item_hold(%L)', t.tab, t.ty);
        n := n + 1;
    END LOOP;
    RETURN n;
END
$$;
REVOKE EXECUTE ON FUNCTION engine_item_holds_ensure() FROM PUBLIC;
SELECT engine_item_holds_ensure();

-- No trigger sees a DROP TABLE. `engine migrate` calls this at the end of
-- each migration's transaction (up or down), so one that takes a held item
-- away is refused as a whole.
CREATE FUNCTION engine_item_holds_check() RETURNS void
    LANGUAGE plpgsql
    AS $$
DECLARE
    h record;
    there boolean;
BEGIN
    FOR h IN SELECT target_type, target_id FROM engine_legal_holds
             WHERE lifted_at IS NULL AND kind = 'item'
    LOOP
        there := to_regclass(format('%I', 'content_' || h.target_type)) IS NOT NULL;
        IF there THEN
            EXECUTE format('SELECT EXISTS (SELECT 1 FROM %I WHERE id = $1)',
                'content_' || h.target_type) INTO there USING h.target_id;
        END IF;
        IF NOT there THEN
            PERFORM engine_legal_hold_refuse(h.target_type || ' #' || h.target_id);
        END IF;
    END LOOP;
END
$$;

-- migrate:down
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM engine_legal_holds WHERE lifted_at IS NULL AND kind = 'item') THEN
        RAISE EXCEPTION 'legal holds on items stand: lift them before undoing this migration';
    END IF;
END
$$;
DROP FUNCTION engine_item_holds_check();
DROP FUNCTION engine_item_holds_ensure();
DROP FUNCTION engine_held_drafts_hold() CASCADE;
DROP FUNCTION engine_staged_drafts_hold() CASCADE;
DROP FUNCTION engine_revisions_hold() CASCADE;
DROP FUNCTION engine_item_hold() CASCADE;
DROP TABLE engine_held_drafts;
