-- Hammerwright `auth` v0.9: passwordless sign-in, part 2 (holds with a
-- reason code, the emailed sign-in link and 6-digit code).

-- Holds on a sign-in target: `email:<address>` (an account, known or not)
-- or `net:<address or IPv6 prefix>`. Every hold records why (`reason`,
-- see `engine_auth::signin::reason`); an account's owner is told once.
CREATE TABLE engine_auth_holds (
    id bigserial PRIMARY KEY,
    key text NOT NULL,
    reason text NOT NULL,
    created_at timestamptz NOT NULL,
    until timestamptz NOT NULL
);
CREATE INDEX engine_auth_holds_key ON engine_auth_holds (key, until);
CREATE INDEX engine_auth_holds_until ON engine_auth_holds (until);

-- Emailed sign-ins, one per browser that asked. Only hashes are stored:
-- the browser's cookie, the link's token, and the code bound to the
-- browser (SHA-256 of the browser token and the code, so the six digits
-- cannot be guessed from the table alone). Used once, by `DELETE`.
CREATE TABLE engine_email_signins (
    browser_hash bytea PRIMARY KEY,
    link_hash bytea NOT NULL UNIQUE,
    code_hash bytea NOT NULL,
    user_id bigint NOT NULL REFERENCES engine_users (id) ON DELETE CASCADE,
    attempts integer NOT NULL DEFAULT 0,
    expires_at timestamptz NOT NULL
);
CREATE INDEX engine_email_signins_expiry ON engine_email_signins (expires_at);
CREATE INDEX engine_email_signins_user ON engine_email_signins (user_id);
