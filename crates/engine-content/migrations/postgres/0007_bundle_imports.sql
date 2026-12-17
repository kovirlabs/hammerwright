-- Environment bundles waiting between their check and their apply
-- (spec v1.2, environments): the uploaded bundle, already checked, kept so
-- the phone's "apply" needs no second upload. Only the account that
-- uploaded it may apply it, once (the apply deletes the row); rows older
-- than a day are removed when the next check is made. Never secrets: a
-- bundle carries none (D001).
--
-- Expand-only: a new table.
CREATE TABLE engine_bundle_imports (
    token text PRIMARY KEY CHECK (length(token) BETWEEN 16 AND 64),
    user_id bigint NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    body bytea NOT NULL
);
CREATE INDEX engine_bundle_imports_created ON engine_bundle_imports (created_at);

-- migrate:down
DROP TABLE engine_bundle_imports;
