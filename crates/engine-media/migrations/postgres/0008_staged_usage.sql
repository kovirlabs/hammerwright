-- Uses by drafts staged over published items (D053) count beside the live
-- version's: a file only a staged draft names is in use too. The rows are
-- derived; the index is built anew when the site next starts, as its layout
-- names the drafts' table from now on.
ALTER TABLE engine_media_usage
    ADD COLUMN staged boolean NOT NULL DEFAULT false,
    DROP CONSTRAINT engine_media_usage_pkey,
    ADD PRIMARY KEY (content_type, item_id, media_id, field, staged);

-- migrate:down
DELETE FROM engine_media_usage WHERE staged;
ALTER TABLE engine_media_usage
    DROP CONSTRAINT engine_media_usage_pkey,
    DROP COLUMN staged,
    ADD PRIMARY KEY (content_type, item_id, media_id, field);
