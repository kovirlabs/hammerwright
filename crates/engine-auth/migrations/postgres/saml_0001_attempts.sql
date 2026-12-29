-- migrate:target users
-- `saml` feature: sign-ins at SAML identity providers. Linked identities are
-- in `engine_oidc_identities` with those of OpenID Connect, their issuer
-- `saml:` and the provider's entity id.

-- Sign-ins in progress (at most ten minutes). The browser holds a random
-- token in a cookie, this table its SHA-256. The provider's answer comes
-- without the cookie and finds its row by the request it answers; what it
-- said waits in `answer`, sealed with a key made from a ticket only the
-- browser is given (this table has the ticket's SHA-256). The row is deleted
-- when cookie and ticket come together.
CREATE TABLE engine_saml_attempts (
    token_hash bytea PRIMARY KEY,
    request_id text NOT NULL UNIQUE,
    provider text NOT NULL,
    -- `link`: a signed-in account (user_id) adds this provider.
    purpose text NOT NULL CHECK (purpose IN ('login', 'link')),
    user_id bigint REFERENCES engine_users (id) ON DELETE CASCADE,
    next text NOT NULL DEFAULT '/',
    ticket_hash bytea,
    answer bytea,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    CHECK ((ticket_hash IS NULL) = (answer IS NULL))
);
CREATE INDEX engine_saml_attempts_expires ON engine_saml_attempts (expires_at);

-- Assertions used, on any node, until they would have expired anyway.
CREATE TABLE engine_saml_assertions (
    issuer text NOT NULL,
    assertion_id text NOT NULL,
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (issuer, assertion_id)
);
CREATE INDEX engine_saml_assertions_expires ON engine_saml_assertions (expires_at);
-- migrate:down
DROP TABLE engine_saml_assertions;
DROP TABLE engine_saml_attempts;
