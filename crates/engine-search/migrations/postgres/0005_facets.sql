-- What visitors may filter the results by (`[search] facets`): each
-- document's values as `name:value` (`topics:forging`, `level:beginner`).
-- NULL for a document with none, and the index leaves those out, so a site
-- without facets pays nothing for it. Only adds: an engine of the version
-- before keeps searching and indexing beside it. Facets are off until
-- site.toml names them, and naming them needs `engine search reindex`, so
-- the index is not emptied here.
ALTER TABLE engine_search ADD COLUMN facets text[];
CREATE INDEX engine_search_facets ON engine_search USING gin (facets)
    WHERE facets IS NOT NULL;

-- migrate:down
DROP INDEX engine_search_facets;
ALTER TABLE engine_search DROP COLUMN facets;
