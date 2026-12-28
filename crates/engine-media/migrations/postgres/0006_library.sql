-- The asset library (spec v1.2; DECISIONS.md, "Asset library"): what an
-- editor writes about a file, how long it may be used, and the point a
-- crop keeps in view. These columns are part of the record (D004), so they
-- travel in its sync payload like the older ones.
ALTER TABLE engine_media
    ADD COLUMN title text NOT NULL DEFAULT '' CHECK (length(title) <= 200),
    ADD COLUMN caption text NOT NULL DEFAULT '' CHECK (length(caption) <= 1000),
    ADD COLUMN credit text NOT NULL DEFAULT '' CHECK (length(credit) <= 300),
    -- Licence or rights note: for editors, never handed to templates.
    ADD COLUMN rights_note text NOT NULL DEFAULT '' CHECK (length(rights_note) <= 2000),
    -- The last day (UTC) the file may be used.
    ADD COLUMN rights_expires date,
    ADD COLUMN keywords text NOT NULL DEFAULT '' CHECK (length(keywords) <= 500),
    -- 0 to 1 from the left and from the top; null is the centre.
    ADD COLUMN focal_x double precision CHECK (focal_x BETWEEN 0 AND 1),
    ADD COLUMN focal_y double precision CHECK (focal_y BETWEEN 0 AND 1),
    -- This cell's own note, like `upload_id`: the public files were taken
    -- away ([media] withdraw_expired).
    ADD COLUMN withdrawn_at timestamptz,
    ADD CONSTRAINT engine_media_focal CHECK ((focal_x IS NULL) = (focal_y IS NULL));
CREATE INDEX engine_media_rights ON engine_media (rights_expires) WHERE rights_expires IS NOT NULL;
CREATE INDEX engine_media_withdrawn ON engine_media (id) WHERE withdrawn_at IS NOT NULL;

-- Cropped copies made for `media(id, ratio="16:9")`: derived files, so
-- they are not part of the record (a new crop is not a change of the file).
CREATE TABLE engine_media_crops (
    media_id bigint NOT NULL REFERENCES engine_media (id) ON DELETE CASCADE,
    -- Hash of the file's contents, the shape, the focal point and the
    -- settings: part of the copies' file names.
    key text NOT NULL,
    -- `16x9` in lowest terms, or `full` for the whole picture.
    ratio text NOT NULL,
    -- The widest copy a named rendition asks for; 0 without one.
    max_width integer NOT NULL,
    -- The focal point, in percent: `050033`.
    focal text NOT NULL,
    -- [[width, height], ...], smallest first.
    sizes jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (media_id, key)
);

-- Which content items use which file: derived from the items as they are
-- (never their revisions), written in each save's transaction, rebuilt when
-- the content types change. No foreign key: an item may name a file that is
-- gone, and that must not refuse its save.
CREATE TABLE engine_media_usage (
    content_type text NOT NULL,
    item_id bigint NOT NULL,
    media_id bigint NOT NULL,
    -- The field, `cover`, or `sections.hero` for a block.
    field text NOT NULL,
    PRIMARY KEY (content_type, item_id, media_id, field)
);
CREATE INDEX engine_media_usage_media ON engine_media_usage (media_id);
-- The content types the index was built for (one row).
CREATE TABLE engine_media_usage_state (
    one boolean PRIMARY KEY DEFAULT true CHECK (one),
    layout text NOT NULL,
    built_at timestamptz NOT NULL DEFAULT now()
);

-- migrate:down
DROP TABLE engine_media_usage_state;
DROP TABLE engine_media_usage;
DROP TABLE engine_media_crops;
ALTER TABLE engine_media
    DROP COLUMN withdrawn_at,
    DROP COLUMN focal_x,
    DROP COLUMN focal_y,
    DROP COLUMN keywords,
    DROP COLUMN rights_expires,
    DROP COLUMN rights_note,
    DROP COLUMN credit,
    DROP COLUMN caption,
    DROP COLUMN title;
