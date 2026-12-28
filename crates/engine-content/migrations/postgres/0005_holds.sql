-- Embargoes (spec v1.2): an item is never published before a hold on it
-- ends. The content store checks the holds on every save that publishes
-- (`Action::Publish`, inside the save's transaction), so no path (the
-- admin, the API, a workflow's last approval, a release, the CLI) can
-- publish it early, and nothing reaches the site, its feeds, sitemap,
-- search or webhooks before then.
--
-- `source` names who set the hold: `item` (the item's own embargo) or
-- `release:<id>` (an embargoed release holds each of its members). A hold
-- that has ended does nothing; they are removed when the item is
-- published, and by the hourly cleanup.
--
-- Expand-only: a new table. Cell-local, like workflow state (D040).
CREATE TABLE engine_publish_holds (
    item_type text NOT NULL CHECK (length(item_type) BETWEEN 1 AND 64),
    item_id bigint NOT NULL,
    source text NOT NULL CHECK (length(source) BETWEEN 1 AND 64),
    until timestamptz NOT NULL,
    PRIMARY KEY (item_type, item_id, source)
);

-- migrate:down
DROP TABLE engine_publish_holds;
