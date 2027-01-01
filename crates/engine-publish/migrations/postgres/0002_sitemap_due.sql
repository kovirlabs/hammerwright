-- A page rendered on demand before its publish batch is in the index by the
-- time the batch runs, which then took it for an old page and left it out of
-- the sitemap. Such a page is due until a sitemap is written with it.
--
-- Expand-only: an older binary leaves the column alone.
ALTER TABLE engine_pages ADD COLUMN sitemap_due boolean NOT NULL DEFAULT false;
CREATE INDEX engine_pages_sitemap_due ON engine_pages (path) WHERE sitemap_due;

-- migrate:down
DROP INDEX engine_pages_sitemap_due;
ALTER TABLE engine_pages DROP COLUMN sitemap_due;
