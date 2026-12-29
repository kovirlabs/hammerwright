-- migrate:target users
-- A deleted role leaves a notice (0013_outbox.sql): its grants on single
-- items are in the site's database.
CREATE FUNCTION engine_role_deleted() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    INSERT INTO engine_outbox (kind, body)
        VALUES ('role_gone', jsonb_build_object('name', OLD.name));
    RETURN NULL;
END
$$;
CREATE TRIGGER engine_role_deleted AFTER DELETE ON engine_roles
    FOR EACH ROW EXECUTE FUNCTION engine_role_deleted();
-- migrate:down
DROP TRIGGER engine_role_deleted ON engine_roles;
DROP FUNCTION engine_role_deleted();
