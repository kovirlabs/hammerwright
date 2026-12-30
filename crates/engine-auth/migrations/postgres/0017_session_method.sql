-- migrate:target users
-- What a session's sign-in used, for the second factor a role may ask for:
-- only a passkey, or a password with a TOTP code, answers it. NULL for the
-- sessions there are now and those an older release starts.
ALTER TABLE engine_sessions
    ADD COLUMN method text
        CHECK (method IN ('passkey', 'added', 'password', 'email', 'provider')),
    ADD COLUMN totp boolean NOT NULL DEFAULT false;
-- migrate:down
ALTER TABLE engine_sessions DROP COLUMN method, DROP COLUMN totp;
