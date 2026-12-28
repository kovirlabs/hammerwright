-- Draft-over-live revisions (spec v1.2, D053): at most one staged draft
-- per published item, beside its live row. The content row stays the only
-- thing public reads see; nothing public reads this table. Publishing the
-- draft is the item's normal versioned save, which removes the row in the
-- same transaction.
--
-- `version` is the draft's own (conflict checks, approvals). It comes from
-- a sequence, so it changes with every save and is never used twice: an
-- approval of one draft cannot match another staged later. `base_version`
-- is the live version it was made from; it is not published over another.
-- `fields` holds every field as save input (terms as names, relations as
-- ids).
--
-- Expand-only: a new table. Cell-local working state, never synced (D040).
CREATE TABLE engine_staged_drafts (
    item_type text NOT NULL CHECK (length(item_type) BETWEEN 1 AND 64),
    item_id bigint NOT NULL,
    version serial NOT NULL,
    base_version integer NOT NULL,
    slug text NOT NULL,
    fields jsonb NOT NULL,
    source_version integer,
    author text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (item_type, item_id)
);

-- migrate:down
DROP TABLE engine_staged_drafts;
