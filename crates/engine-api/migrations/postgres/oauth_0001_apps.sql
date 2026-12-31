-- migrate:target users
-- Apps that may ask an account for access (OAuth 2.1), what accounts gave
-- them, and the tokens made from that. Codes, secrets and tokens are random
-- and stored as their SHA-256 only.
CREATE TABLE engine_oauth_apps (
    id bigserial PRIMARY KEY,
    client_id text NOT NULL UNIQUE,
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    -- Null: a public app (on a phone or a desktop), which can keep no secret.
    secret_hash bytea,
    redirect_uris jsonb NOT NULL,
    -- The most it may ask for, written as in engine_api_tokens.
    scopes jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

-- One consent: what its code is bound to, and the family of its tokens.
-- Revoking the row ends the code and every token at once.
CREATE TABLE engine_oauth_grants (
    id bigserial PRIMARY KEY,
    app_id bigint NOT NULL REFERENCES engine_oauth_apps (id) ON DELETE CASCADE,
    user_id bigint NOT NULL REFERENCES engine_users (id) ON DELETE CASCADE,
    scopes jsonb NOT NULL,
    -- The site the tokens are for (their audience).
    resource text NOT NULL,
    code_hash bytea NOT NULL UNIQUE,
    code_expires_at timestamptz NOT NULL,
    code_used_at timestamptz,
    redirect_uri text NOT NULL,
    challenge text NOT NULL,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    last_used_at timestamptz,
    revoked_at timestamptz
);
CREATE INDEX engine_oauth_grants_user ON engine_oauth_grants (user_id);
CREATE INDEX engine_oauth_grants_app ON engine_oauth_grants (app_id);
CREATE INDEX engine_oauth_grants_code_expires ON engine_oauth_grants (code_expires_at);

CREATE TABLE engine_oauth_tokens (
    id bigserial PRIMARY KEY,
    grant_id bigint NOT NULL REFERENCES engine_oauth_grants (id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('access', 'refresh')),
    token_hash bytea NOT NULL UNIQUE,
    scopes jsonb NOT NULL,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    -- An access token revoked on its own, or a refresh token already used:
    -- kept until it expires, so using it again is noticed.
    ended_at timestamptz
);
CREATE INDEX engine_oauth_tokens_grant ON engine_oauth_tokens (grant_id);
CREATE INDEX engine_oauth_tokens_expires ON engine_oauth_tokens (expires_at);

-- migrate:down
DROP TABLE engine_oauth_tokens;
DROP TABLE engine_oauth_grants;
DROP TABLE engine_oauth_apps;
