-- The site's sign-in policy (one row). Passwords are off until an
-- administrator turns them on after reading the disclosure; every change
-- is also written to the audit log. Privileged accounts never sign in
-- with a password, whatever this says.
CREATE TABLE engine_auth_policy (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    passwords boolean NOT NULL DEFAULT false,
    -- The disclosure version acknowledged when passwords were turned on.
    disclosure text,
    changed_by text,
    changed_at timestamptz
);
INSERT INTO engine_auth_policy (id) VALUES (true);
