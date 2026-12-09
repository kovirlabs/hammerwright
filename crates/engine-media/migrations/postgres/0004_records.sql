-- Federation-ready records (D004): media become records; a public file is
-- published, a private one (a form attachment) never is.
SELECT engine_records_adopt('engine_media', 'created_at', 'updated_at', 'NOT private', false);

-- migrate:down
SELECT engine_records_drop('engine_media');
