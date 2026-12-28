-- Row-level security by organisation in the site's own database: the keys a
-- transaction carries and the helper that puts a table under them, as
-- orgs_0002_row_security.sql made them beside the organisations. With one
-- database these are the same functions again.
CREATE OR REPLACE FUNCTION engine_org_id() RETURNS bigint
    LANGUAGE sql STABLE PARALLEL SAFE
    AS $$ SELECT nullif(current_setting('hammerwright.org_id', true), '')::bigint $$;
CREATE OR REPLACE FUNCTION engine_user_id() RETURNS bigint
    LANGUAGE sql STABLE PARALLEL SAFE
    AS $$ SELECT nullif(current_setting('hammerwright.user_id', true), '')::bigint $$;
CREATE OR REPLACE FUNCTION engine_org_rows(t regclass) RETURNS void
    LANGUAGE plpgsql
    AS $$
BEGIN
    EXECUTE format('ALTER TABLE %s ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('CREATE POLICY engine_org ON %s
        USING (org_id = engine_org_id()) WITH CHECK (org_id = engine_org_id())', t);
END
$$;
REVOKE EXECUTE ON FUNCTION engine_org_rows(regclass) FROM PUBLIC;
-- migrate:down
-- They stay: tables under row-level security use them, and with one database
-- they are orgs_0002_row_security.sql's.
SELECT 1;
