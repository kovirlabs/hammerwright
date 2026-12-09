-- Hammerwright `organisations` feature (v0.9): accounts belong to
-- organisations, with a role in each; invitations by email; an owner
-- hand-over that the new owner accepts.

CREATE TABLE engine_organisations (
    id bigserial PRIMARY KEY,
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    created_by bigint REFERENCES engine_users (id) ON DELETE SET NULL,
    -- A hand-over the owner offered and the member has not accepted yet.
    handover_to bigint REFERENCES engine_users (id) ON DELETE SET NULL,
    handover_until timestamptz,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    CHECK ((handover_to IS NULL) = (handover_until IS NULL))
);
CREATE INDEX engine_organisations_creator ON engine_organisations (created_by);

-- One row per account and organisation. `owner` and `admin` are the
-- engine's roles (they manage the organisation); the others are the site's
-- (`[auth.organisations] roles`).
CREATE TABLE engine_org_members (
    org_id bigint NOT NULL REFERENCES engine_organisations (id) ON DELETE CASCADE,
    user_id bigint NOT NULL REFERENCES engine_users (id) ON DELETE CASCADE,
    role text NOT NULL CHECK (role ~ '^[a-z][a-z0-9_-]{0,31}$'),
    joined_at timestamptz NOT NULL,
    PRIMARY KEY (org_id, user_id)
);
CREATE INDEX engine_org_members_user ON engine_org_members (user_id);
-- Exactly one owner is the engine's rule; at most one is the database's.
CREATE UNIQUE INDEX engine_org_members_owner ON engine_org_members (org_id)
    WHERE role = 'owner';

-- The link carries a random token; only its SHA-256 is stored.
CREATE TABLE engine_org_invitations (
    id bigserial PRIMARY KEY,
    token_hash bytea NOT NULL UNIQUE,
    org_id bigint NOT NULL REFERENCES engine_organisations (id) ON DELETE CASCADE,
    email text NOT NULL CHECK (email = lower(email) AND length(email) BETWEEN 3 AND 254),
    role text NOT NULL CHECK (role ~ '^[a-z][a-z0-9_-]{0,31}$' AND role <> 'owner'),
    invited_by bigint REFERENCES engine_users (id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    accepted_at timestamptz,
    accepted_by bigint REFERENCES engine_users (id) ON DELETE SET NULL
);
-- One open invitation per address and organisation: inviting again
-- replaces it.
CREATE UNIQUE INDEX engine_org_invitations_open ON engine_org_invitations (org_id, email)
    WHERE accepted_at IS NULL;
CREATE INDEX engine_org_invitations_inviter ON engine_org_invitations (invited_by);
CREATE INDEX engine_org_invitations_acceptor ON engine_org_invitations (accepted_by);
-- Expired open invitations are pruned when new ones are sent.
CREATE INDEX engine_org_invitations_expiry ON engine_org_invitations (expires_at)
    WHERE accepted_at IS NULL;
