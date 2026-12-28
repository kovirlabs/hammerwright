-- A review with steps is about one version of the draft (security review,
-- 2026-12-28): approvals given to an earlier version do not carry over to
-- an edited one. Null (a review sent by an older engine): not known, so
-- such a review starts at its first step again when it is next opened.
--
-- Expand-only: a nullable column.
ALTER TABLE engine_workflow ADD COLUMN version int;

-- migrate:down
ALTER TABLE engine_workflow DROP COLUMN version;
