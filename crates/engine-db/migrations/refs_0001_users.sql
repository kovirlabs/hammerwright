-- Site tables name accounts by id alone: accounts may be in a database of
-- their own, which no foreign key reaches (DECISIONS.md, "Accounts in the
-- users database"). A column declares what the foreign key's ON DELETE did,
-- and the relay runs it when the account is gone.
--
-- The declaration is the column's comment: only the table's owner writes
-- one, and it goes with the table.

-- Declare `c` of table `t` an account's id; when the account is deleted its
-- rows are deleted ('delete') or lose it ('set null'). Drops the foreign key
-- an earlier release gave the column. For migrations (the owner).
CREATE FUNCTION engine_user_ref(t regclass, c name, gone text) RETURNS void
    LANGUAGE plpgsql
    AS $$
DECLARE
    k name;
BEGIN
    IF gone NOT IN ('delete', 'set null') THEN
        RAISE EXCEPTION 'engine_user_ref takes delete or set null, not %', gone;
    END IF;
    FOR k IN SELECT f.conname FROM pg_constraint f
        JOIN pg_attribute a ON a.attrelid = f.conrelid AND a.attnum = ANY (f.conkey)
        WHERE f.conrelid = t AND f.contype = 'f' AND a.attname = c
          AND f.confrelid = to_regclass('engine_users')
    LOOP
        EXECUTE format('ALTER TABLE %s DROP CONSTRAINT %I', t, k);
    END LOOP;
    EXECUTE format('COMMENT ON COLUMN %s.%I IS %L', t, c, 'engine_users: ' || gone);
END
$$;
REVOKE EXECUTE ON FUNCTION engine_user_ref(regclass, name, text) FROM PUBLIC;

-- The account `u` is gone: do what every declared column says. Harmless to
-- run again. It runs as the owner, as a foreign key's action does, so rows
-- under row-level security are reached; only the owner's own tables in this
-- schema count, so nobody else's comment (on a temporary table) is acted on.
CREATE FUNCTION engine_user_gone(u bigint) RETURNS void
    LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
    AS $$
DECLARE
    r record;
BEGIN
    FOR r IN SELECT c.oid::regclass AS t, a.attname AS col, d.description AS gone
        FROM pg_description d
        JOIN pg_class c ON c.oid = d.objoid AND d.classoid = 'pg_class'::regclass
        JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = d.objsubid
            AND NOT a.attisdropped
        WHERE d.objsubid > 0 AND d.description LIKE 'engine\_users: %'
          AND c.relkind IN ('r', 'p') AND c.relpersistence <> 't'
          AND pg_get_userbyid(c.relowner) = current_user
        ORDER BY c.oid, a.attnum
    LOOP
        IF r.gone = 'engine_users: delete' THEN
            EXECUTE format('DELETE FROM %s WHERE %I = $1', r.t, r.col) USING u;
        ELSIF r.gone = 'engine_users: set null' THEN
            EXECUTE format('UPDATE %s SET %I = NULL WHERE %I = $1', r.t, r.col, r.col) USING u;
        END IF;
    END LOOP;
END
$$;
-- migrate:down
DROP FUNCTION engine_user_gone(bigint);
DROP FUNCTION engine_user_ref(regclass, name, text);
