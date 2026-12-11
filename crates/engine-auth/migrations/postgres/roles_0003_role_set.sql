-- The role set (g2a, R14). Three privileged roles administer the back end
-- and never edit content; content roles never touch the back end:
--   super_admin  security policy, the control room, every role;
--   admin        site settings, components, accounts below administrator;
--   developer    components, models, redirects, webhooks, jobs;
--   editor, contributor, member (end user), and roles made in the admin.
-- `privilege` marks the three; they cannot be edited or deleted, and an
-- account holding one holds no content role. `is_admin` stays: it means
-- "administers settings and accounts" (super_admin, admin).
ALTER TABLE engine_roles ADD COLUMN privilege text
    CHECK (privilege IN ('super_admin', 'admin', 'developer'));
INSERT INTO engine_roles (name, label, is_admin, privilege, grants) VALUES
    ('super_admin', 'Super-administrator', true, 'super_admin', '{}'),
    ('admin', 'Administrator', true, 'admin', '{}'),
    ('developer', 'Developer', false, 'developer', '{}')
ON CONFLICT (name) DO UPDATE SET is_admin = EXCLUDED.is_admin,
    privilege = EXCLUDED.privilege, grants = '{}', version = engine_roles.version + 1;
INSERT INTO engine_roles (name, label, grants) VALUES
    ('contributor', 'Contributor',
     '{"types": {"*": {"view": true, "create": true, "edit": true}}}'),
    ('member', 'Member', '{}')
ON CONFLICT (name) DO NOTHING;
ALTER TABLE engine_roles ADD CONSTRAINT engine_roles_admin_is_privileged
    CHECK (NOT is_admin OR privilege IN ('super_admin', 'admin'));

-- Upgrade: an account that held the old all-powerful `admin` (content
-- included) chooses its role on its next admin visit. The flag sits on
-- the role row so the per-request roles query carries it at no cost.
ALTER TABLE engine_user_roles ADD COLUMN choose boolean NOT NULL DEFAULT false;
UPDATE engine_user_roles SET choose = true WHERE role = 'admin';

-- A privileged role change waiting for a second administrator (one per
-- account; a newer request replaces it). With one administrator the
-- change is confirmed at once with two distinct credentials instead.
CREATE TABLE engine_role_requests (
    user_id bigint PRIMARY KEY REFERENCES engine_users (id) ON DELETE CASCADE,
    roles text[] NOT NULL,
    requested_by bigint NOT NULL REFERENCES engine_users (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL
);
