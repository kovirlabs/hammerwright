-- Hammerwright `auth` v0.9: passwordless sign-in, part 1 (passkeys,
-- recovery codes, single-use setup links).

-- The WebAuthn user handle: random, never the account number or address,
-- so a passkey reveals nothing about the account.
ALTER TABLE engine_users
    ADD COLUMN passkey_handle bytea NOT NULL DEFAULT uuid_send(gen_random_uuid());
CREATE UNIQUE INDEX engine_users_passkey_handle ON engine_users (passkey_handle);

-- One row per registered passkey. A credential belongs to one account
-- (the unique credential id): accounts cannot share passkeys.
CREATE TABLE engine_passkeys (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES engine_users (id) ON DELETE CASCADE,
    credential_id bytea NOT NULL UNIQUE,
    -- The COSE key as the authenticator sent it, and its algorithm.
    public_key bytea NOT NULL,
    alg integer NOT NULL,
    sign_count bigint NOT NULL DEFAULT 0,
    -- Synced passkey (phone, password manager) or bound to one device.
    backup_eligible boolean NOT NULL,
    aaguid bytea NOT NULL,
    name text NOT NULL,
    created_at timestamptz NOT NULL,
    last_used_at timestamptz
);
CREATE INDEX engine_passkeys_user ON engine_passkeys (user_id);

-- Challenges handed to the browser; each is consumed by the answer to it.
-- Only the SHA-256 is stored. `user_id` is set for enrolment (and NULL for
-- sign-in, where the passkey names the account).
CREATE TABLE engine_passkey_challenges (
    challenge_hash bytea PRIMARY KEY,
    purpose text NOT NULL CHECK (purpose IN ('register', 'login')),
    user_id bigint REFERENCES engine_users (id) ON DELETE CASCADE,
    expires_at timestamptz NOT NULL
);
CREATE INDEX engine_passkey_challenges_expiry ON engine_passkey_challenges (expires_at);

-- Single-use recovery codes (SHA-256 of each; they are 80-bit random).
CREATE TABLE engine_recovery_codes (
    code_hash bytea PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES engine_users (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL,
    used_at timestamptz
);
CREATE INDEX engine_recovery_codes_user ON engine_recovery_codes (user_id);

-- Single-use setup links (the first administrator, accounts made without
-- a password): following one leads to passkey enrolment.
CREATE TABLE engine_setup_links (
    token_hash bytea PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES engine_users (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    used_at timestamptz
);
CREATE INDEX engine_setup_links_user ON engine_setup_links (user_id);
