-- The redirects manager (the contrib set): redirects kept in the
-- database, written into the published output as one file that the file
-- server keeps in memory (engine_core::redirects), so a request never
-- queries for them. A change to the table is a change for the publisher:
-- one `engine_changes` row of the pseudo type `_redirects` per statement,
-- after which it writes the file again.
CREATE TABLE engine_redirects (
    id bigserial PRIMARY KEY,
    from_path text NOT NULL UNIQUE
        CHECK (from_path LIKE '/%' AND length(from_path) <= 2000),
    to_url text NOT NULL DEFAULT '' CHECK (length(to_url) <= 2000),
    status smallint NOT NULL CHECK (status IN (301, 302, 410)),
    note text NOT NULL DEFAULT '' CHECK (length(note) <= 500),
    -- Added by the engine when a published item's slug changed.
    auto boolean NOT NULL DEFAULT false,
    version integer NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((status = 410) = (to_url = ''))
);
CREATE INDEX engine_redirects_to ON engine_redirects (to_url);

CREATE FUNCTION engine_record_redirects_change() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    change_id bigint;
BEGIN
    INSERT INTO engine_changes (content_type, item_id, op)
        VALUES ('_redirects', 0, TG_OP)
        RETURNING id INTO change_id;
    PERFORM pg_notify('engine_changes', change_id::text);
    RETURN NULL;
END
$$;

CREATE TRIGGER engine_redirects_changed
    AFTER INSERT OR UPDATE OR DELETE ON engine_redirects
    FOR EACH STATEMENT EXECUTE FUNCTION engine_record_redirects_change();
