-- A resumable upload puts its file into the library once (DECISIONS.md,
-- "Resumable uploads: finish is idempotent"). `upload_id` is the upload's
-- id, set only for files that came through a resumable upload: a finish
-- asked again after a crash between the library's commit and the upload's
-- `done` note finds this row instead of adding the file twice. It stays in
-- this cell, like the upload's parts on disk.
ALTER TABLE engine_media ADD COLUMN upload_id text CHECK (length(upload_id) <= 80);
CREATE UNIQUE INDEX engine_media_upload_id ON engine_media (upload_id) WHERE upload_id IS NOT NULL;

-- migrate:down
DROP INDEX engine_media_upload_id;
ALTER TABLE engine_media DROP COLUMN upload_id;
