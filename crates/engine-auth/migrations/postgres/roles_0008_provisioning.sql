-- migrate:target users
-- Groups at identity providers and SCIM clients, the roles they give, and
-- the accounts a SCIM client keeps.

-- A `source` is `scim`, or `oidc:<name>` or `saml:<name>` with the
-- provider's name in site.toml. Of a provider's groups only those with a
-- role below are kept, as its last sign-in had them.
CREATE TABLE engine_groups (
    id bigserial PRIMARY KEY,
    source text NOT NULL,
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 255),
    external_id text CHECK (length(external_id) BETWEEN 1 AND 255),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (source, name),
    UNIQUE (source, external_id)
);
CREATE TABLE engine_group_members (
    group_id bigint NOT NULL REFERENCES engine_groups (id) ON DELETE CASCADE,
    user_id bigint NOT NULL REFERENCES engine_users (id) ON DELETE CASCADE,
    PRIMARY KEY (group_id, user_id)
);
CREATE INDEX engine_group_members_user ON engine_group_members (user_id);

-- One role for a group. Of several that match an account, the one with the
-- lowest `priority` counts. Never a privileged role: the code checks what
-- the role is, this refuses the three by name.
CREATE TABLE engine_group_roles (
    id bigserial PRIMARY KEY,
    source text NOT NULL,
    group_name text NOT NULL CHECK (length(group_name) BETWEEN 1 AND 255),
    role text NOT NULL REFERENCES engine_roles (name) ON DELETE CASCADE
        CHECK (role NOT IN ('super_admin', 'admin', 'developer')),
    priority integer NOT NULL UNIQUE CHECK (priority BETWEEN 1 AND 10000),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (source, group_name)
);
-- The role an account last got from a group: what it loses when no group
-- matches any more. A role given by hand is not here.
CREATE TABLE engine_mapped_roles (
    user_id bigint PRIMARY KEY REFERENCES engine_users (id) ON DELETE CASCADE,
    role text NOT NULL
);

-- The accounts a SCIM client made; it sees and changes no others.
CREATE TABLE engine_scim_users (
    user_id bigint PRIMARY KEY REFERENCES engine_users (id) ON DELETE CASCADE,
    -- The client's id for the person: sealed, and found by its SHA-256.
    external_id text NOT NULL DEFAULT '',
    external_hash bytea UNIQUE,
    -- Blocked by the client, so the client may lift it.
    blocked boolean NOT NULL DEFAULT false,
    -- Deleted by the client: blocked here, and gone for the client.
    deleted_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE engine_scim_tokens (
    id bigserial PRIMARY KEY,
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    token_hash bytea NOT NULL UNIQUE,
    prefix text NOT NULL,
    created_by bigint REFERENCES engine_users (id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz,
    revoked_at timestamptz
);
-- migrate:down
DROP TABLE engine_scim_tokens;
DROP TABLE engine_scim_users;
DROP TABLE engine_mapped_roles;
DROP TABLE engine_group_roles;
DROP TABLE engine_group_members;
DROP TABLE engine_groups;
