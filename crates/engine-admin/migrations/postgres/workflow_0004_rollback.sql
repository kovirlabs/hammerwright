-- Wrought `workflow` feature, v1.2: rolling a release back in one action,
-- scheduled unpublish (per release and per item) and release embargoes.
--
-- Expand-only: nullable columns, a new table and index, and a state check
-- that admits one more value (`unpublished`), which the previous release
-- never writes.
--
-- Cell-local workflow state, not federated site data (D040).

ALTER TABLE engine_releases DROP CONSTRAINT IF EXISTS engine_releases_state_check;
ALTER TABLE engine_releases ADD CONSTRAINT engine_releases_state_check
    CHECK (state IN ('draft', 'scheduled', 'published', 'rolled_back', 'unpublished', 'failed'));

-- unpublish_at: a published release's members go back to draft then.
-- embargo_until: never published before then (each member is held in
-- engine_publish_holds too, so no other path publishes it early).
-- copied_from: the rolled-back or unpublished release this one copies.
ALTER TABLE engine_releases
    ADD COLUMN unpublish_at timestamptz,
    ADD COLUMN embargo_until timestamptz,
    ADD COLUMN ended_at timestamptz,
    ADD COLUMN copied_from bigint REFERENCES engine_releases (id) ON DELETE SET NULL;
-- The due job's query: published releases to take down, by time.
CREATE INDEX engine_releases_unpublish_due ON engine_releases (unpublish_at)
    WHERE state = 'published' AND unpublish_at IS NOT NULL;

-- The version the publish wrote, so the rollback can tell a member edited
-- since (null for releases published before this migration: then the
-- draft version plus one, which a status-only save writes).
ALTER TABLE engine_release_items ADD COLUMN published_version integer;

-- Scheduled unpublish of one item: the release due job makes it a draft
-- at unpublish_at (once across nodes: the row is deleted in the save's
-- transaction).
CREATE TABLE engine_item_unpublish (
    item_type text NOT NULL CHECK (length(item_type) BETWEEN 1 AND 64),
    item_id bigint NOT NULL,
    unpublish_at timestamptz NOT NULL,
    set_by bigint REFERENCES engine_users (id) ON DELETE SET NULL,
    PRIMARY KEY (item_type, item_id)
);
CREATE INDEX engine_item_unpublish_due ON engine_item_unpublish (unpublish_at);
-- migrate:down
DROP TABLE engine_item_unpublish;
ALTER TABLE engine_release_items DROP COLUMN published_version;
ALTER TABLE engine_releases
    DROP COLUMN copied_from,
    DROP COLUMN ended_at,
    DROP COLUMN embargo_until,
    DROP COLUMN unpublish_at;
-- Both states mean the release's pages are off the site again.
UPDATE engine_releases SET state = 'rolled_back' WHERE state = 'unpublished';
ALTER TABLE engine_releases DROP CONSTRAINT engine_releases_state_check;
ALTER TABLE engine_releases ADD CONSTRAINT engine_releases_state_check
    CHECK (state IN ('draft', 'scheduled', 'published', 'rolled_back', 'failed'));
