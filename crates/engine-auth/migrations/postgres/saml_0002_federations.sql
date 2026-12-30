-- migrate:target users
-- `saml` feature: identity providers of a federation, from its signed
-- metadata. Public data: names, addresses and public keys of institutions.

-- The entity a sign-in went to: the answer must be that one's. A name in
-- `provider` can stand for a whole federation.
ALTER TABLE engine_saml_attempts ADD COLUMN entity_id text NOT NULL DEFAULT '';

-- The last good copy of what the site uses of the metadata. A row counts
-- until `expires_at`, and only while `settings` is the SHA-256 of the
-- federation's settings that chose and verified it (its address, pinned
-- certificates and allow list).
CREATE TABLE engine_saml_entities (
    -- The `name` of the `[[auth.saml_federation]]`.
    feed text NOT NULL,
    entity_id text NOT NULL,
    settings bytea NOT NULL,
    name text NOT NULL,
    -- Names, scopes and entity id in lower case, for the chooser.
    search text NOT NULL,
    listed boolean NOT NULL,
    sso_url text NOT NULL,
    keys text[] NOT NULL,
    scopes text[] NOT NULL,
    expires_at timestamptz NOT NULL,
    fetched_at timestamptz NOT NULL,
    PRIMARY KEY (feed, entity_id)
);
-- migrate:down
DROP TABLE engine_saml_entities;
ALTER TABLE engine_saml_attempts DROP COLUMN entity_id;
