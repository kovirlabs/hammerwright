-- Federation-ready records (D004, D036): organisations and their
-- memberships are site data, so they become records tables like terms,
-- media and content (record id, origin cell, clock, delete marker, site
-- owner, published; see records/0001_cell). Never published: they are not
-- public pages. Existing rows are backfilled; memberships have no change
-- time, so their id and clock both come from `joined_at`.
--
-- Invitations stay cell-local, like the other one-time links (emailed
-- sign-in, verification): a pending token hash never travels. Accounts,
-- sessions, jobs and the audit log get no records columns either (D036).
--
-- Row-level security (organisations/0002_row_security) is unchanged: the
-- policies key on `org_id`, and the stamp trigger only reads `engine_cell`.
SELECT engine_records_adopt('engine_organisations', 'created_at', 'updated_at', NULL, false);
SELECT engine_records_adopt('engine_org_members', 'joined_at', 'joined_at', NULL, false);

-- migrate:down
SELECT engine_records_drop('engine_org_members');
SELECT engine_records_drop('engine_organisations');
