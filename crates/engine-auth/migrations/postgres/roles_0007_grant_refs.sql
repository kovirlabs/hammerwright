-- The accounts these tables name may be in a database of their own
-- (DECISIONS.md, "Accounts in the users database"): each column says what
-- becomes of its rows when the account is deleted, and an earlier release's
-- foreign keys go.
SELECT engine_user_ref('engine_object_grants', 'user_id', 'delete');
-- A deleted role's grants go through the outbox too (roles_0006_outbox.sql).
ALTER TABLE engine_object_grants DROP CONSTRAINT IF EXISTS engine_object_grants_role_fkey;
-- migrate:down
-- The declarations are comments on the columns, and go with their tables. The
-- foreign keys don't come back: the accounts may be in another database.
SELECT 1;
