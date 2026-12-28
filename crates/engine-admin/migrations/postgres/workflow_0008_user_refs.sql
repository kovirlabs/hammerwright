-- The accounts these tables name may be in a database of their own
-- (DECISIONS.md, "Accounts in the users database"): each column says what
-- becomes of its rows when the account is deleted, and an earlier release's
-- foreign keys go.
SELECT engine_user_ref('engine_workflow', 'submitted_by', 'set null');
SELECT engine_user_ref('engine_workflow_log', 'user_id', 'set null');
SELECT engine_user_ref('engine_workflow_step', 'user_id', 'set null');
SELECT engine_user_ref('engine_workflow', 'assignee', 'set null');
SELECT engine_user_ref('engine_workflow_approval', 'user_id', 'delete');
SELECT engine_user_ref('engine_workflow_comment', 'user_id', 'set null');
SELECT engine_user_ref('engine_releases', 'created_by', 'set null');
SELECT engine_user_ref('engine_releases', 'scheduled_by', 'set null');
SELECT engine_user_ref('engine_release_items', 'added_by', 'set null');
SELECT engine_user_ref('engine_item_unpublish', 'set_by', 'set null');
-- migrate:down
-- The declarations are comments on the columns, and go with their tables. The
-- foreign keys don't come back: the accounts may be in another database.
SELECT 1;
