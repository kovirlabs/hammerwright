-- Wrought `workflow` feature, v1.2: releases, a set of drafts across items
-- previewed as a whole site and published together, now or at a set time.
--
-- Expand-only (the expand/contract rule, `engine migrate lint`): new tables
-- only, so the previous release keeps running against this schema during a
-- rolling deploy.
--
-- Cell-local workflow state, not federated site data (D040).

-- draft: being built; scheduled: publishes at publish_at; published: its
-- members were written in one transaction; failed: a publish was refused
-- (last_error says why; it can be fixed and scheduled again);
-- rolled_back: reserved for the rollback of a published release.
CREATE TABLE engine_releases (
    id bigserial PRIMARY KEY,
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 200),
    state text NOT NULL DEFAULT 'draft'
        CHECK (state IN ('draft', 'scheduled', 'published', 'rolled_back', 'failed')),
    publish_at timestamptz,
    created_by bigint REFERENCES engine_users (id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    scheduled_by bigint REFERENCES engine_users (id) ON DELETE SET NULL,
    published_at timestamptz,
    last_error text NOT NULL DEFAULT '' CHECK (length(last_error) <= 2000),
    CHECK (state <> 'scheduled' OR publish_at IS NOT NULL)
);
-- The due job's query: scheduled releases by time.
CREATE INDEX engine_releases_due ON engine_releases (publish_at) WHERE state = 'scheduled';

-- A release's items. draft_version is the draft it publishes (the item's
-- version when it was added or last approved); live_version the published
-- revision it replaces (null: never published). approved_version equals
-- draft_version once that draft cleared its approval. `open` is true
-- while the release is not published or rolled back, so an item is in at
-- most one open release.
CREATE TABLE engine_release_items (
    id bigserial PRIMARY KEY,
    release_id bigint NOT NULL REFERENCES engine_releases (id) ON DELETE CASCADE,
    item_type text NOT NULL CHECK (length(item_type) BETWEEN 1 AND 64),
    item_id bigint NOT NULL,
    draft_version integer NOT NULL,
    live_version integer,
    approved_version integer,
    open boolean NOT NULL DEFAULT true,
    added_by bigint REFERENCES engine_users (id) ON DELETE SET NULL,
    added_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (release_id, item_type, item_id)
);
CREATE UNIQUE INDEX engine_release_items_one_open
    ON engine_release_items (item_type, item_id) WHERE open;
-- migrate:down
DROP TABLE engine_release_items;
DROP TABLE engine_releases;
