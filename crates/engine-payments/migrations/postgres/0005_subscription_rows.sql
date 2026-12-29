-- With the `organisations` feature: subscriptions under row-level security
-- (DECISIONS.md, "Row-level security by organisation"). An organisation's
-- subscriptions show only in a transaction keyed to it; a person's own
-- only in one keyed to that account. The engine's checks (owner or admin
-- manages an organisation's) come first; this is the second lock.
ALTER TABLE engine_subscriptions
    ADD CONSTRAINT engine_subscriptions_org_fk
    FOREIGN KEY (org_id) REFERENCES engine_organisations (id) ON DELETE RESTRICT;
SELECT engine_org_rows('engine_subscriptions');
CREATE POLICY engine_subscriptions_own ON engine_subscriptions
    USING (subscriber = 'person' AND user_id = engine_user_id())
    WITH CHECK (subscriber = 'person' AND user_id = engine_user_id());
