-- The archive (docs: "Content", "Retention and legal holds"): an archived
-- item is an ordinary draft with a row here. Public reads look for
-- published items only, so they gain no condition; a binary from before
-- this migration sees a draft, and the triggers keep it from changing one.
--
-- Expand-only: new tables, functions and triggers.

-- Cell-local, like staged drafts: another cell sees the draft.
CREATE TABLE engine_archived_items (
    item_type text NOT NULL,
    item_id bigint NOT NULL,
    archived_at timestamptz NOT NULL DEFAULT now(),
    archived_by text,
    PRIMARY KEY (item_type, item_id)
);

-- Per type: archive after so many days without a change, and delete so
-- many days after archiving. No row: nothing happens by itself.
CREATE TABLE engine_content_retention (
    item_type text PRIMARY KEY,
    archive_days integer NOT NULL CHECK (archive_days BETWEEN 1 AND 36500),
    delete_days integer CHECK (delete_days BETWEEN 1 AND 36500),
    set_by text,
    set_at timestamptz NOT NULL DEFAULT now()
);

-- SQLSTATE HW002 (engine_content::store turns it into a message).
CREATE FUNCTION engine_archive_refuse(ty text, item bigint) RETURNS void
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM engine_archived_items a
               WHERE a.item_type = ty AND a.item_id = item) THEN
        RAISE EXCEPTION '% #% is in the archive: restore it first', ty, item
            USING ERRCODE = 'HW002';
    END IF;
END
$$;

-- On every content table; TG_ARGV[0] is the type's name. Every save sets
-- `version`; a migration that fills a new column does not, and passes.
CREATE FUNCTION engine_item_archive() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF TG_OP = 'TRUNCATE' THEN
        DELETE FROM engine_archived_items WHERE item_type = TG_ARGV[0];
        RETURN NULL;
    END IF;
    IF TG_OP = 'DELETE' THEN
        DELETE FROM engine_archived_items WHERE item_type = TG_ARGV[0] AND item_id = OLD.id;
        RETURN OLD;
    END IF;
    PERFORM engine_archive_refuse(TG_ARGV[0], OLD.id);
    RETURN NEW;
END
$$;

CREATE FUNCTION engine_staged_drafts_archive() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    PERFORM engine_archive_refuse(NEW.item_type, NEW.item_id);
    RETURN NEW;
END
$$;
CREATE TRIGGER engine_staged_drafts_archive
    BEFORE INSERT OR UPDATE ON engine_staged_drafts
    FOR EACH ROW EXECUTE FUNCTION engine_staged_drafts_archive();

-- Why an item cannot be archived now, or NULL: an open release would
-- publish it, or a review waits for somebody's answer. Both tables come
-- from the `workflow` feature, which a site may not have.
CREATE FUNCTION engine_archive_blocked(ty text, item bigint) RETURNS text
    LANGUAGE plpgsql STABLE
    AS $$
DECLARE
    r text;
BEGIN
    IF to_regclass('engine_release_items') IS NOT NULL THEN
        EXECUTE 'SELECT r.name FROM engine_release_items i
                 JOIN engine_releases r ON r.id = i.release_id
                 WHERE i.item_type = $1 AND i.item_id = $2 AND i.open LIMIT 1'
            INTO r USING ty, item;
        IF r IS NOT NULL THEN
            RETURN 'cannot be archived: the item is in the release `' || r
                || '`; take it out of the release first';
        END IF;
    END IF;
    IF to_regclass('engine_workflow') IS NOT NULL THEN
        EXECUTE 'SELECT state FROM engine_workflow WHERE item_type = $1 AND item_id = $2'
            INTO r USING ty, item;
        IF r IS NOT NULL THEN
            RETURN 'cannot be archived: the item is in review; decide or withdraw the review first';
        END IF;
    END IF;
    RETURN NULL;
END
$$;

-- An archived page is off the site already: the time set for that is
-- dropped, or it would take the page down again after a later restore.
CREATE FUNCTION engine_archive_unschedule(ty text, item bigint) RETURNS void
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF to_regclass('engine_item_unpublish') IS NOT NULL THEN
        EXECUTE 'DELETE FROM engine_item_unpublish WHERE item_type = $1 AND item_id = $2'
            USING ty, item;
    END IF;
END
$$;

-- A file that a held item shows (its live version or its staged draft, by
-- the index of uses) stays with it. On `engine_media`.
CREATE FUNCTION engine_media_item_hold() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
DECLARE
    u record;
BEGIN
    IF to_regclass('engine_media_usage') IS NULL THEN
        RETURN OLD;
    END IF;
    FOR u IN SELECT DISTINCT content_type, item_id FROM engine_media_usage
             WHERE media_id = OLD.id ORDER BY 1, 2
    LOOP
        IF engine_legal_held('item', u.content_type, u.item_id) THEN
            PERFORM engine_legal_hold_refuse(
                'file #' || OLD.id || ' is shown by ' || u.content_type || ' #' || u.item_id
                || ', which');
        END IF;
    END LOOP;
    RETURN OLD;
END
$$;

-- As in 0011, with the archive's triggers and the media table's.
CREATE OR REPLACE FUNCTION engine_item_holds_ensure() RETURNS integer
    LANGUAGE plpgsql
    AS $$
DECLARE
    t record;
    n integer := 0;
BEGIN
    FOR t IN
        SELECT c.oid::regclass AS tab, c.oid AS id,
               convert_from(substring(g.tgargs FROM 1 FOR length(g.tgargs) - 1), 'UTF8') AS ty
        FROM pg_class c
        JOIN pg_namespace s ON s.oid = c.relnamespace AND s.nspname = current_schema()
        JOIN pg_trigger g ON g.tgrelid = c.oid AND g.tgname = c.relname || '_changes'
            AND g.tgnargs = 1
        WHERE c.relkind = 'r' AND c.relname LIKE 'content\_%'
          AND EXISTS (SELECT 1 FROM pg_attribute a
                      WHERE a.attrelid = c.oid AND a.attname = 'deleted' AND NOT a.attisdropped)
          AND (SELECT count(*) FROM pg_trigger h WHERE h.tgrelid = c.oid
               AND h.tgname IN ('engine_item_hold', 'engine_item_archive')) < 2
        ORDER BY c.relname
    LOOP
        IF NOT EXISTS (SELECT 1 FROM pg_trigger WHERE tgrelid = t.id
                       AND tgname = 'engine_item_hold') THEN
            EXECUTE format('CREATE TRIGGER engine_item_hold BEFORE DELETE OR UPDATE OF id, deleted
                ON %s FOR EACH ROW EXECUTE FUNCTION engine_item_hold(%L)', t.tab, t.ty);
            EXECUTE format('CREATE TRIGGER engine_item_hold_truncate BEFORE TRUNCATE
                ON %s FOR EACH STATEMENT EXECUTE FUNCTION engine_item_hold(%L)', t.tab, t.ty);
        END IF;
        IF NOT EXISTS (SELECT 1 FROM pg_trigger WHERE tgrelid = t.id
                       AND tgname = 'engine_item_archive') THEN
            -- A new table: marks left by a dropped type of the same name
            -- are not about its items.
            DELETE FROM engine_archived_items WHERE item_type = t.ty;
            EXECUTE format('CREATE TRIGGER engine_item_archive
                BEFORE DELETE OR UPDATE OF version, status
                ON %s FOR EACH ROW EXECUTE FUNCTION engine_item_archive(%L)', t.tab, t.ty);
            EXECUTE format('CREATE TRIGGER engine_item_archive_truncate BEFORE TRUNCATE
                ON %s FOR EACH STATEMENT EXECUTE FUNCTION engine_item_archive(%L)', t.tab, t.ty);
        END IF;
        n := n + 1;
    END LOOP;
    IF to_regclass('engine_media') IS NOT NULL
       AND NOT EXISTS (SELECT 1 FROM pg_trigger WHERE tgrelid = to_regclass('engine_media')
                       AND tgname = 'engine_media_item_hold') THEN
        CREATE TRIGGER engine_media_item_hold BEFORE DELETE ON engine_media
            FOR EACH ROW EXECUTE FUNCTION engine_media_item_hold();
    END IF;
    RETURN n;
END
$$;
SELECT engine_item_holds_ensure();

-- migrate:down
-- Archived items become plain drafts.
DROP FUNCTION engine_media_item_hold() CASCADE;
DROP FUNCTION engine_archive_unschedule(text, bigint);
DROP FUNCTION engine_archive_blocked(text, bigint);
DROP FUNCTION engine_staged_drafts_archive() CASCADE;
DROP FUNCTION engine_item_archive() CASCADE;
DROP FUNCTION engine_archive_refuse(text, bigint);
DROP TABLE engine_content_retention;
DROP TABLE engine_archived_items;
CREATE OR REPLACE FUNCTION engine_item_holds_ensure() RETURNS integer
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
