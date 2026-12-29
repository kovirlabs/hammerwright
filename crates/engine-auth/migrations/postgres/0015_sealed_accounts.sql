-- migrate:target users
-- Accounts' addresses and names, sealed (DECISIONS.md, "Sealed addresses
-- and names"). An account is found by a keyed hash of its address
-- (engine_user_index), so neither a copy of the database nor a guess
-- hashed without the key tells who has an account.
--
-- Until `engine keys move-accounts` switches a site over, `email` and
-- `name` hold the plain values and the release before this one goes on
-- working. After it they are empty and the trigger below refuses a plain
-- one, whoever writes it.

-- One row. `current`: the index key every account has a row for.
CREATE TABLE engine_account_sealing (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    sealed boolean NOT NULL DEFAULT false,
    current bigint,
    sealed_at timestamptz
);
INSERT INTO engine_account_sealing DEFAULT VALUES;

-- Random keys, wrapped like the accounts' data keys. More than one row only
-- while `engine keys reindex` goes on.
CREATE TABLE engine_index_keys (
    id bigserial PRIMARY KEY,
    key_id text NOT NULL,
    wrapped text NOT NULL,
    wrapped_at timestamptz NOT NULL
);
ALTER TABLE engine_account_sealing
    ADD FOREIGN KEY (current) REFERENCES engine_index_keys (id);

-- HMAC-SHA256 of an account's address under each index key. Its primary
-- key is what keeps an address to one account.
CREATE TABLE engine_user_index (
    hash bytea PRIMARY KEY CHECK (length(hash) = 32),
    user_id bigint NOT NULL REFERENCES engine_users (id) ON DELETE CASCADE,
    index_key bigint NOT NULL REFERENCES engine_index_keys (id),
    UNIQUE (user_id, index_key)
);
CREATE INDEX engine_user_index_key ON engine_user_index (index_key, user_id);

ALTER TABLE engine_users ALTER COLUMN email DROP NOT NULL;
ALTER TABLE engine_users ADD COLUMN email_sealed text;
ALTER TABLE engine_users ADD COLUMN name_sealed text;
-- What the move still has to do, found without reading every account.
CREATE INDEX engine_users_unsealed ON engine_users (id) WHERE email_sealed IS NULL;
CREATE INDEX engine_users_plain ON engine_users (id) WHERE email IS NOT NULL;

CREATE FUNCTION engine_users_sealing() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
DECLARE
    moved boolean;
    fresh boolean;
BEGIN
    IF NEW.email IS NULL AND NEW.name = '' THEN
        RETURN NEW;
    END IF;
    -- Whether the writer sealed what it wrote (the release before doesn't).
    fresh := NEW.email_sealed IS NOT NULL AND (TG_OP = 'INSERT'
        OR NEW.email_sealed IS DISTINCT FROM OLD.email_sealed
        OR (NEW.email IS NOT DISTINCT FROM OLD.email AND NEW.name = OLD.name));
    -- The switch takes this row for itself, so it waits for this write and
    -- no write slips past it.
    SELECT s.sealed INTO moved FROM engine_account_sealing s FOR SHARE;
    IF moved THEN
        IF NOT fresh THEN
            RAISE EXCEPTION 'account addresses are sealed: this engine is too old, or has no key'
                USING ERRCODE = 'HWA02';
        END IF;
        NEW.email := NULL;
        NEW.name := '';
    ELSIF NOT fresh AND TG_OP = 'UPDATE' THEN
        -- Sealed copies of the values before: made again by the move.
        NEW.email_sealed := NULL;
        NEW.name_sealed := NULL;
        DELETE FROM engine_user_index WHERE user_id = NEW.id;
    END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER engine_users_sealing BEFORE INSERT OR UPDATE OF email, name ON engine_users
    FOR EACH ROW EXECUTE FUNCTION engine_users_sealing();
-- migrate:down
-- Sealed addresses are the only copy after the move: going back needs them
-- in plain text first.
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM engine_users WHERE email IS NULL) THEN
        RAISE EXCEPTION 'account addresses are sealed: run `engine keys move-accounts --back` first';
    END IF;
END
$$;
DROP TRIGGER engine_users_sealing ON engine_users;
DROP FUNCTION engine_users_sealing();
DROP INDEX engine_users_plain;
DROP INDEX engine_users_unsealed;
ALTER TABLE engine_users DROP COLUMN name_sealed;
ALTER TABLE engine_users DROP COLUMN email_sealed;
ALTER TABLE engine_users ALTER COLUMN email SET NOT NULL;
DROP TABLE engine_user_index;
DROP TABLE engine_account_sealing;
DROP TABLE engine_index_keys;
-- Counters of rate limits by hash; they last a day at most.
DELETE FROM engine_auth_events WHERE key LIKE 'email:%' AND key NOT LIKE '%@%';
DELETE FROM engine_auth_holds WHERE key LIKE 'email:%' AND key NOT LIKE '%@%';
DELETE FROM engine_email_signins WHERE email NOT LIKE '%@%';
