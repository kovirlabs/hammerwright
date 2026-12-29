-- migrate:target users
-- One random data key per account, wrapped by a key that is not in the
-- database (engine_lifecycle::userkeys). It seals the account's fields that
-- are only displayed; `key_id` names what wrapped it. Deleting the account
-- deletes the key, and with it what any copy of those fields was worth.
-- Rows stored before this are sealed by a batch (`engine keys seal`, and
-- every start of the server), not here.
CREATE TABLE engine_user_keys (
    user_id bigint PRIMARY KEY REFERENCES engine_users (id) ON DELETE CASCADE,
    key_id text NOT NULL,
    wrapped text NOT NULL,
    wrapped_at timestamptz NOT NULL
);
-- migrate:down
-- What was sealed can't be read without its data key: these fields are only
-- displayed, so they are emptied rather than left as noise. Accounts,
-- sessions and links to providers stay.
UPDATE engine_sessions SET ip = NULL WHERE ip LIKE 'v2:%';
UPDATE engine_sessions SET user_agent = NULL WHERE user_agent LIKE 'v2:%';
UPDATE engine_known_devices SET name = '' WHERE name LIKE 'v2:%';
DO $$
BEGIN
    IF to_regclass('engine_oidc_identities') IS NOT NULL THEN
        UPDATE engine_oidc_identities SET email = '' WHERE email LIKE 'v2:%';
    END IF;
END
$$;
DROP TABLE engine_user_keys;
