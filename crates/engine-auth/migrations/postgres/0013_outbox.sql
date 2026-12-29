-- migrate:target users
-- What a change to accounts owes the site's database: an audit row, or the
-- clean-up after a deleted account or role. Written in the change's own
-- transaction, so it is there exactly when the change is; relayed after the
-- commit and removed once the site's database has it
-- (engine_auth::outbox). `key` lets the site's database refuse a second
-- copy; it is random, so it stays unique when a restored backup hands out
-- the same ids again.
CREATE TABLE engine_outbox (
    id bigserial PRIMARY KEY,
    key uuid NOT NULL DEFAULT gen_random_uuid() UNIQUE,
    at timestamptz NOT NULL DEFAULT clock_timestamp(),
    kind text NOT NULL CHECK (kind IN ('audit', 'user_gone', 'role_gone')),
    body jsonb NOT NULL
);

-- Whatever deletes an account (the engine, an app, psql) leaves the notice.
CREATE FUNCTION engine_user_deleted() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    INSERT INTO engine_outbox (kind, body)
        VALUES ('user_gone', jsonb_build_object('id', OLD.id));
    RETURN NULL;
END
$$;
CREATE TRIGGER engine_user_deleted AFTER DELETE ON engine_users
    FOR EACH ROW EXECUTE FUNCTION engine_user_deleted();
-- migrate:down
DROP TRIGGER engine_user_deleted ON engine_users;
DROP FUNCTION engine_user_deleted();
DROP TABLE engine_outbox;
