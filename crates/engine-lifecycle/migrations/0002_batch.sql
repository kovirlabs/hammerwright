-- Bulk actions and imports (the contrib set): each item is audited on its
-- own, and every row of one batch carries the same id, so "what did this
-- bulk publish do" is one search.
ALTER TABLE engine_audit ADD COLUMN batch text;
CREATE INDEX engine_audit_batch ON engine_audit (batch, id) WHERE batch IS NOT NULL;
