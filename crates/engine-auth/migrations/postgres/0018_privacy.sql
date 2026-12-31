-- Privacy tooling (spec v1.3; docs: "Privacy"): what was asked for about a
-- person, and the list of erased people. In the site's database, beside the
-- job queue that does the work. Expand-only: new tables. Cell-local (D040).

-- An export, a check of what an erasure would do, or an erasure. The rows
-- are removed by age (`engine_auth::privacy::prune`).
CREATE TABLE engine_privacy_requests (
    id bigserial PRIMARY KEY,
    kind text NOT NULL CHECK (kind IN ('export', 'check', 'erase')),
    status text NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'running', 'done', 'refused', 'failed')),
    -- Whom it is about: an account, or somebody known by an address only.
    account_id bigint,
    -- The address, sealed with the index key `sealed_with` if the site has
    -- one. Removed when an erasure is done.
    address text,
    sealed_with bigint,
    asked_by bigint,
    -- Asked for by the person, on their account page.
    own boolean NOT NULL DEFAULT false,
    -- What was found or done: counts and reasons, never an address.
    report jsonb,
    -- The export (a zip), sealed like the address.
    file bytea,
    file_sealed_with bigint,
    created_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    expires_at timestamptz NOT NULL
);
CREATE INDEX engine_privacy_requests_account ON engine_privacy_requests (account_id, id DESC);
CREATE INDEX engine_privacy_requests_expiry ON engine_privacy_requests (expires_at);
SELECT engine_user_ref('engine_privacy_requests', 'asked_by', 'set null');

-- Who was erased, to do it again after a restore: an account's number and
-- keyed hashes of the address, never the address. Never removed.
CREATE TABLE engine_erased (
    -- The same in the copy beside the backups.
    key text PRIMARY KEY CHECK (key ~ '^[0-9a-f]{32}$'),
    account_id bigint,
    -- [{"key": <fingerprint of the index key>, "hash": <hex>}]
    hashes jsonb NOT NULL DEFAULT '[]',
    erased_at timestamptz NOT NULL
);
CREATE INDEX engine_erased_account ON engine_erased (account_id);
-- migrate:down
DROP TABLE engine_erased;
DROP TABLE engine_privacy_requests;
