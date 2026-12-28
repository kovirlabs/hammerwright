-- XLIFF imports waiting between their preview and their apply (spec v1.2,
-- translation workflow): the uploaded file, already checked, kept so the
-- phone's "apply" needs no second upload. Only the account that uploaded
-- it may apply it, once (the apply deletes the row in its own
-- transaction); rows older than a day are removed when the next preview
-- is made.
--
-- Expand-only: a new table.
CREATE TABLE engine_translation_imports (
    token text PRIMARY KEY CHECK (length(token) BETWEEN 16 AND 64),
    user_id bigint NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    body bytea NOT NULL
);
CREATE INDEX engine_translation_imports_created ON engine_translation_imports (created_at);

-- migrate:down
DROP TABLE engine_translation_imports;
