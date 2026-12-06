-- Fresh credential checks (g2a, R17). A session remembers when its
-- account last proved a credential (sign-in, or a re-check on
-- /account/recheck/) and which one (`passkey:<id>` or `code`; NULL for a
-- sign-in), so a change that needs two distinct credentials can tell them
-- apart. Publishing needs a check within the policy's minutes (default 4
-- hours, 15 minutes to 12 hours); role and security changes need one
-- within the last few minutes whatever the policy says.
ALTER TABLE engine_sessions
    ADD COLUMN checked_at timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN checked_with text;
ALTER TABLE engine_auth_policy
    ADD COLUMN recheck_minutes integer NOT NULL DEFAULT 240
        CHECK (recheck_minutes BETWEEN 15 AND 720);
