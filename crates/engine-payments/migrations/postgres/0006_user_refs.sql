-- The accounts these tables name may be in a database of their own
-- (DECISIONS.md, "Accounts in the users database"): each column says what
-- becomes of its rows when the account is deleted, and an earlier release's
-- foreign keys go.
SELECT engine_user_ref('engine_cart_lines', 'user_id', 'delete');
SELECT engine_user_ref('engine_orders', 'user_id', 'set null');
SELECT engine_user_ref('engine_donations', 'user_id', 'set null');
SELECT engine_user_ref('engine_subscriptions', 'user_id', 'set null');
-- Organisations are with the accounts. Nothing deletes one; what would must
-- end its subscriptions first, as this key insisted.
ALTER TABLE engine_subscriptions DROP CONSTRAINT IF EXISTS engine_subscriptions_org_fk;
-- migrate:down
-- The declarations are comments on the columns, and go with their tables. The
-- foreign keys don't come back: the accounts may be in another database.
SELECT 1;
