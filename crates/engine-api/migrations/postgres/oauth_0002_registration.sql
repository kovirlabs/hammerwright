-- migrate:target users
-- Apps that register themselves (RFC 7591), and the site's switch for it.
ALTER TABLE engine_oauth_apps
    ADD COLUMN self_registered boolean NOT NULL DEFAULT false,
    -- An administrator looked at a self-registered app and let it be.
    ADD COLUMN approved_at timestamptz,
    -- Blocked: it can ask nobody, and its tokens don't work.
    ADD COLUMN blocked_at timestamptz,
    -- The last time an account said yes. Null: never used.
    ADD COLUMN consented_at timestamptz;
CREATE INDEX engine_oauth_apps_self ON engine_oauth_apps (created_at) WHERE self_registered;

-- One row. New registrations lock it, so they take turns at the cap, and
-- none slips in after the switch is off.
CREATE TABLE engine_oauth_policy (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    registration boolean NOT NULL DEFAULT false,
    changed_by text,
    changed_at timestamptz
);
INSERT INTO engine_oauth_policy (id) VALUES (true);

-- migrate:down
DROP TABLE engine_oauth_policy;
-- Without the columns nothing would mark them as unchecked or blocked.
DELETE FROM engine_oauth_apps WHERE self_registered OR blocked_at IS NOT NULL;
DROP INDEX engine_oauth_apps_self;
ALTER TABLE engine_oauth_apps
    DROP COLUMN self_registered,
    DROP COLUMN approved_at,
    DROP COLUMN blocked_at,
    DROP COLUMN consented_at;
