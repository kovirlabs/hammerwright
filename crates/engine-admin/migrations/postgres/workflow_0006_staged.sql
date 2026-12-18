-- Draft-over-live revisions in reviews and releases (spec v1.2, D053): a
-- review or a release member is about the item's own row (a draft) or
-- about the draft staged over its live version (content/0008_staged_drafts).
-- Their versions count separately, so which one is recorded.
--
-- Expand-only: defaulted columns (older binaries only know drafts).
ALTER TABLE engine_release_items ADD COLUMN staged boolean NOT NULL DEFAULT false;
ALTER TABLE engine_workflow ADD COLUMN staged boolean NOT NULL DEFAULT false;

-- migrate:down
ALTER TABLE engine_workflow DROP COLUMN staged;
ALTER TABLE engine_release_items DROP COLUMN staged;
