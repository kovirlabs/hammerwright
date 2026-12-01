-- Internationalisation: a translatable item's document carries its
-- language (NULL for items of types that are not translatable, found in
-- every language), and is stemmed with that language's text search
-- configuration (`lang`, per row since 0001). The index is rebuilt by the
-- engine, as after a crash.
ALTER TABLE engine_search ADD COLUMN locale text;
TRUNCATE engine_search;
