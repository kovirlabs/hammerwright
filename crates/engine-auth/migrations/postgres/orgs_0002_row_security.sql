-- Hammerwright `organisations` feature (v0.9): row-level security by
-- organisation, the second lock behind the engine's own checks. The engine
-- keys each transaction with `SET LOCAL` (`engine_db::scope`); a policy
-- reads the key through the functions below. No key, or another
-- organisation's, shows none of an organisation's rows.
--
-- Policies bind the request role (`NOBYPASSRLS`, not the owner). The
-- tables' owner, which runs the migrations, is not filtered (no `FORCE`),
-- and foreign-key cascades (deleting an account) run as the owner.

-- An unset key reads '' once a `SET LOCAL` of it has ended in the session:
-- both are NULL here, and `= NULL` matches nothing.
CREATE FUNCTION engine_org_id() RETURNS bigint
    LANGUAGE sql STABLE PARALLEL SAFE
    AS $$ SELECT nullif(current_setting('hammerwright.org_id', true), '')::bigint $$;
CREATE FUNCTION engine_user_id() RETURNS bigint
    LANGUAGE sql STABLE PARALLEL SAFE
    AS $$ SELECT nullif(current_setting('hammerwright.user_id', true), '')::bigint $$;
CREATE FUNCTION engine_link_token() RETURNS bytea
    LANGUAGE sql STABLE PARALLEL SAFE
    AS $$ SELECT decode(nullif(current_setting('hammerwright.link_token', true), ''), 'hex') $$;

-- One line in a site's migration makes its table organisation-owned: a
-- table with an `org_id` column gets row-level security and the policy
-- `org_id = engine_org_id()` for reads and writes. Only the owner runs
-- migrations, so only the owner may call it.
CREATE FUNCTION engine_org_rows(t regclass) RETURNS void
    LANGUAGE plpgsql
    AS $$
BEGIN
    EXECUTE format('ALTER TABLE %s ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('CREATE POLICY engine_org ON %s
        USING (org_id = engine_org_id()) WITH CHECK (org_id = engine_org_id())', t);
END
$$;
REVOKE EXECUTE ON FUNCTION engine_org_rows(regclass) FROM PUBLIC;

-- Members: an organisation's rows; an account also reads its own
-- memberships everywhere (the list of its organisations).
SELECT engine_org_rows('engine_org_members');
CREATE POLICY engine_org_members_own ON engine_org_members FOR SELECT
    USING (user_id = engine_user_id());

-- Invitations: an organisation's rows; the holder of a link reads and
-- claims its own invitation (before it knows the organisation).
SELECT engine_org_rows('engine_org_invitations');
CREATE POLICY engine_org_invitations_link_read ON engine_org_invitations FOR SELECT
    USING (token_hash = engine_link_token());
CREATE POLICY engine_org_invitations_link_claim ON engine_org_invitations FOR UPDATE
    USING (token_hash = engine_link_token());
