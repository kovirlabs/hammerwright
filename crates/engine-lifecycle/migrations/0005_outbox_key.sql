-- Audit rows that come from the users database's outbox carry its key, and
-- the index lets each in once.
ALTER TABLE engine_audit ADD COLUMN outbox_key uuid;
CREATE UNIQUE INDEX engine_audit_outbox_key ON engine_audit (outbox_key)
    WHERE outbox_key IS NOT NULL;
-- migrate:down
ALTER TABLE engine_audit DROP COLUMN outbox_key;
