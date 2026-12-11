-- Agency operations: the site's encrypted credentials and its feature flags.
--
-- A credential's value is sealed with the site key (ENGINE_SECRET_KEY or
-- [auth] secret_key_file), bound to its name; the key is never in the
-- database, so a dump holds no usable secret.
CREATE TABLE engine_credentials (
    name text PRIMARY KEY CHECK (name ~ '^[a-z0-9][a-z0-9_.-]{0,63}$'),
    sealed text NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- Feature flags: read from memory by run-time code (loaded at start,
-- refreshed by the server), changed through the control panel or
-- `engine flags`, each change in the audit log.
CREATE TABLE engine_flags (
    name text PRIMARY KEY CHECK (name ~ '^[a-z0-9][a-z0-9_.-]{0,63}$'),
    enabled boolean NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);
