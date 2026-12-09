-- Internationalisation: a translation is its own item, so its changes are
-- audited on their own; each row says which language and which group of
-- translations the item belongs to (NULL for anything not translatable).
ALTER TABLE engine_audit ADD COLUMN locale text;
ALTER TABLE engine_audit ADD COLUMN translation_group text;
CREATE INDEX engine_audit_group ON engine_audit (object_type, translation_group, id DESC)
    WHERE translation_group IS NOT NULL;
