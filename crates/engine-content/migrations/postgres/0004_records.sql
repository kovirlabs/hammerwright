-- Federation-ready records (D004): terms, redirects and every content
-- type's table become records tables (record id, origin cell, clock,
-- delete marker, owner, published); existing rows are backfilled. See
-- records/0001_cell for the functions.
SELECT engine_records_adopt('engine_terms', 'created_at', 'updated_at', NULL, true);
SELECT engine_records_adopt('engine_redirects', 'created_at', 'updated_at', NULL, true);

-- The content types' tables (`content_<type>`, made by `engine types
-- sync`): the ones with the change trigger and a status. Migrations a site
-- generated before records existed still create them without the columns,
-- so `engine migrate` calls this again after every run (a catalog read
-- when there is nothing to do); newer generated migrations adopt their
-- table themselves.
CREATE FUNCTION engine_records_ensure() RETURNS integer
    LANGUAGE plpgsql
    AS $$
DECLARE
    t regclass;
    n integer := 0;
BEGIN
    FOR t IN
        SELECT c.oid::regclass FROM pg_class c
        JOIN pg_namespace s ON s.oid = c.relnamespace AND s.nspname = current_schema()
        WHERE c.relkind = 'r' AND c.relname LIKE 'content\_%'
          AND EXISTS (SELECT 1 FROM pg_trigger g
                      WHERE g.tgrelid = c.oid AND g.tgname = c.relname || '_changes')
          AND EXISTS (SELECT 1 FROM pg_attribute a
                      WHERE a.attrelid = c.oid AND a.attname = 'status' AND NOT a.attisdropped)
          AND NOT EXISTS (SELECT 1 FROM pg_attribute a
                      WHERE a.attrelid = c.oid AND a.attname = 'record_id' AND NOT a.attisdropped)
        ORDER BY c.relname
    LOOP
        PERFORM engine_records_adopt(t, 'created_at', 'updated_at', 'status = ''published''', false);
        n := n + 1;
    END LOOP;
    RETURN n;
END
$$;
REVOKE EXECUTE ON FUNCTION engine_records_ensure() FROM PUBLIC;
SELECT engine_records_ensure();

-- migrate:down
DROP FUNCTION engine_records_ensure();
SELECT engine_records_drop(c.oid::regclass) FROM pg_class c
    JOIN pg_namespace s ON s.oid = c.relnamespace AND s.nspname = current_schema()
    WHERE c.relkind = 'r' AND c.relname LIKE 'content\_%'
      AND EXISTS (SELECT 1 FROM pg_attribute a
                  WHERE a.attrelid = c.oid AND a.attname = 'record_id' AND NOT a.attisdropped);
SELECT engine_records_drop('engine_redirects');
SELECT engine_records_drop('engine_terms');
