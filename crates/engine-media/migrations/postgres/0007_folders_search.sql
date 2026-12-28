-- The asset library, part 2 (DECISIONS.md, "Asset library: renditions,
-- folders, search"): a folder tree and what the search reads.
CREATE TABLE engine_media_folders (
    id bigserial PRIMARY KEY,
    -- Null: at the top. A folder is deleted only when it is empty.
    parent_id bigint REFERENCES engine_media_folders (id) ON DELETE RESTRICT,
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (parent_id <> id)
);
-- One name once in a folder, whatever its case.
CREATE UNIQUE INDEX engine_media_folders_name
    ON engine_media_folders (COALESCE(parent_id, 0), lower(name));
CREATE INDEX engine_media_folders_parent ON engine_media_folders (parent_id);
SELECT engine_records_adopt('engine_media_folders', 'created_at', 'updated_at', NULL, false);

ALTER TABLE engine_media
    ADD COLUMN folder_id bigint REFERENCES engine_media_folders (id) ON DELETE RESTRICT,
    -- The keywords one by one, in lower case.
    ADD COLUMN tags text[] GENERATED ALWAYS AS (
        array_remove(regexp_split_to_array(lower(btrim(keywords)), '\s*,\s*'), '')
    ) STORED,
    -- 'simple': names and captions come in any language. The names' dots,
    -- dashes and underscores would make one word of a file name.
    ADD COLUMN tsv tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('simple'::regconfig, title || ' ' || translate(name || ' ' || original_name, '-_./', '    ')), 'A')
        || setweight(to_tsvector('simple'::regconfig, alt || ' ' || keywords), 'B')
        || setweight(to_tsvector('simple'::regconfig, caption || ' ' || credit), 'C')
    ) STORED;
CREATE INDEX engine_media_folder ON engine_media (folder_id) WHERE folder_id IS NOT NULL;
CREATE INDEX engine_media_tags ON engine_media USING gin (tags);
CREATE INDEX engine_media_tsv ON engine_media USING gin (tsv);

-- migrate:down
ALTER TABLE engine_media DROP COLUMN tsv, DROP COLUMN tags, DROP COLUMN folder_id;
SELECT engine_records_drop('engine_media_folders');
DROP TABLE engine_media_folders;
